//! Cross-platform microphone input capture via `cpal` on a dedicated holding thread.
//!
//! The real-time `cpal` callback writes mono-downmixed `f32` samples into a lock-free
//! single-producer/single-consumer ring (`AtomicU32` slots) with zero allocations,
//! while [`MicCapture::drain_frames`] resamples to 48 kHz and yields exact 960-sample
//! frames for the DSP/Opus stage.

use crate::FRAME_SAMPLES;
use crate::SAMPLE_RATE;
use crate::audio::resample::{MonoResampler, downmix_to_mono};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, SizedSample, StreamConfig};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

/// Capacity of the lock-free capture ring in mono input samples (~2 seconds at 48 kHz).
const RING_SAMPLES: usize = 131_072; // power of 2 for bitmask indexing

/// Errors produced when enumerating or opening an audio capture device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    NoInputDevice,
    DeviceNotFound(String),
    UnsupportedFormat(String),
    StreamFailed(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoInputDevice => write!(f, "no audio input device available"),
            Self::DeviceNotFound(name) => write!(f, "audio input device '{name}' not found"),
            Self::UnsupportedFormat(fmt) => write!(f, "unsupported input sample format: {fmt}"),
            Self::StreamFailed(err) => write!(f, "audio input stream failed: {err}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Lists human-readable names of available audio input devices.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for dev in devices {
        if let Ok(name) = dev.name()
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// Lock-free single-producer/single-consumer ring storing `f32` sample bits.
struct SampleRing {
    buf: Vec<AtomicU32>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    overflows: AtomicUsize,
}

impl SampleRing {
    fn new(power_of_two_len: usize) -> Self {
        let len = power_of_two_len.next_power_of_two().max(2);
        Self {
            buf: (0..len).map(|_| AtomicU32::new(0)).collect(),
            mask: len - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            overflows: AtomicUsize::new(0),
        }
    }

    fn push_one(&self, sample: f32) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let capacity = self.mask + 1;
        if tail.wrapping_sub(head) >= capacity {
            self.overflows.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.buf[tail & self.mask].store(sample.to_bits(), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    fn drain_into(&self, out: &mut Vec<f32>) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let available = tail.wrapping_sub(head);
        if available == 0 {
            return 0;
        }
        out.reserve(available);
        for i in 0..available {
            let bits = self.buf[head.wrapping_add(i) & self.mask].load(Ordering::Relaxed);
            out.push(f32::from_bits(bits));
        }
        self.head
            .store(head.wrapping_add(available), Ordering::Release);
        available
    }
}

/// Active microphone capture handle delivering 48 kHz mono 960-sample frames.
pub struct MicCapture {
    device_name: String,
    sample_rate: u32,
    channels: u16,
    ring: Arc<SampleRing>,
    stream_lost: Arc<AtomicBool>,
    resampler: MonoResampler,
    raw_scratch: Vec<f32>,
    pending_48k: Vec<f32>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl MicCapture {
    /// Opens the named input device, or the system default if `device_name` is `None` or empty.
    pub fn start(device_name: Option<&str>) -> Result<Self, CaptureError> {
        let requested = device_name.unwrap_or("").to_owned();
        let ring = Arc::new(SampleRing::new(RING_SAMPLES));
        let stream_lost = Arc::new(AtomicBool::new(false));
        let (init_tx, init_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();

        let ring_bg = Arc::clone(&ring);
        let lost_bg = Arc::clone(&stream_lost);
        let thread = thread::Builder::new()
            .name("horizon-vc-mic".into())
            .spawn(move || run_capture_thread(requested, ring_bg, lost_bg, init_tx, stop_rx))
            .map_err(|e| CaptureError::StreamFailed(e.to_string()))?;

        match init_rx.recv() {
            Ok(Ok((actual_name, sample_rate, channels))) => {
                let resampler = MonoResampler::new(sample_rate, SAMPLE_RATE)
                    .map_err(|e| CaptureError::StreamFailed(e.into()))?;
                Ok(Self {
                    device_name: actual_name,
                    sample_rate,
                    channels,
                    ring,
                    stream_lost,
                    resampler,
                    raw_scratch: Vec::with_capacity(4096),
                    pending_48k: Vec::with_capacity(FRAME_SAMPLES * 4),
                    stop: Some(stop_tx),
                    thread: Some(thread),
                })
            }
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                Err(CaptureError::StreamFailed(
                    "microphone capture thread exited unexpectedly".into(),
                ))
            }
        }
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn input_sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn input_channels(&self) -> u16 {
        self.channels
    }

    pub fn is_stream_lost(&self) -> bool {
        self.stream_lost.load(Ordering::Acquire)
    }

    pub fn overflow_count(&self) -> usize {
        self.ring.overflows.load(Ordering::Relaxed)
    }

    /// Drains newly captured audio, resamples to 48 kHz mono, and emits every
    /// complete 960-sample (20 ms) frame to `on_frame`.
    pub fn drain_frames(&mut self, mut on_frame: impl FnMut(&[f32; FRAME_SAMPLES])) {
        self.raw_scratch.clear();
        if self.ring.drain_into(&mut self.raw_scratch) == 0 {
            return;
        }
        self.resampler
            .process(&self.raw_scratch, &mut self.pending_48k);
        let (frames, _) = self.pending_48k.as_chunks::<FRAME_SAMPLES>();
        if frames.is_empty() {
            return;
        }
        let consumed = frames.len() * FRAME_SAMPLES;
        for frame in frames {
            on_frame(frame);
        }
        self.pending_48k.drain(..consumed);
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type InitOutcome = Result<(String, u32, u16), CaptureError>;

fn run_capture_thread(
    requested: String,
    ring: Arc<SampleRing>,
    stream_lost: Arc<AtomicBool>,
    init_tx: mpsc::Sender<InitOutcome>,
    stop_rx: mpsc::Receiver<()>,
) {
    let host = cpal::default_host();
    let device = match select_input_device(&host, &requested) {
        Ok(d) => d,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };
    let actual_name = device.name().unwrap_or_else(|_| "default".into());
    let supported = match device.default_input_config() {
        Ok(cfg) => cfg,
        Err(e) => {
            let _ = init_tx.send(Err(CaptureError::StreamFailed(e.to_string())));
            return;
        }
    };

    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels();
    let stream_cfg = supported.config();

    let stream = match open_input_stream(
        &device,
        &stream_cfg,
        supported.sample_format(),
        ring,
        stream_lost,
    ) {
        Ok(s) => s,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };
    if let Err(e) = stream.play() {
        let _ = init_tx.send(Err(CaptureError::StreamFailed(e.to_string())));
        return;
    }

    let _ = init_tx.send(Ok((actual_name, sample_rate, channels)));
    let _ = stop_rx.recv();
    drop(stream);
}

fn select_input_device(host: &cpal::Host, requested: &str) -> Result<Device, CaptureError> {
    if requested.is_empty() {
        return host
            .default_input_device()
            .ok_or(CaptureError::NoInputDevice);
    }
    let devices = host
        .input_devices()
        .map_err(|e| CaptureError::StreamFailed(e.to_string()))?;
    for dev in devices {
        if dev.name().ok().as_deref() == Some(requested) {
            return Ok(dev);
        }
    }
    Err(CaptureError::DeviceNotFound(requested.to_owned()))
}

fn open_input_stream(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    ring: Arc<SampleRing>,
    stream_lost: Arc<AtomicBool>,
) -> Result<cpal::Stream, CaptureError> {
    match format {
        SampleFormat::F32 => build_typed_input::<f32>(device, config, ring, stream_lost),
        SampleFormat::I16 => build_typed_input::<i16>(device, config, ring, stream_lost),
        SampleFormat::U16 => build_typed_input::<u16>(device, config, ring, stream_lost),
        other => Err(CaptureError::UnsupportedFormat(other.to_string())),
    }
}

fn build_typed_input<T>(
    device: &Device,
    config: &StreamConfig,
    ring: Arc<SampleRing>,
    stream_lost: Arc<AtomicBool>,
) -> Result<cpal::Stream, CaptureError>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels as usize;
    let mut mono_scratch = Vec::with_capacity(1024);
    let mut f32_scratch = Vec::with_capacity(2048);

    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                f32_scratch.clear();
                f32_scratch.extend(data.iter().map(|s| s.to_sample::<f32>()));
                mono_scratch.clear();
                downmix_to_mono(&f32_scratch, channels, &mut mono_scratch);
                for &sample in &mono_scratch {
                    if !ring.push_one(sample) {
                        break;
                    }
                }
            },
            move |err| {
                log::warn!("Horizon VoiceChat: microphone input stream error: {err}");
                stream_lost.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| CaptureError::StreamFailed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_ring_preserves_order_and_counts_overflow() {
        let ring = SampleRing::new(4);
        assert!(ring.push_one(0.1));
        assert!(ring.push_one(0.2));
        assert!(ring.push_one(0.3));
        assert!(ring.push_one(0.4));
        assert!(!ring.push_one(0.5));
        assert_eq!(ring.overflows.load(Ordering::Relaxed), 1);

        let mut drained = Vec::new();
        assert_eq!(ring.drain_into(&mut drained), 4);
        assert_eq!(drained, vec![0.1, 0.2, 0.3, 0.4]);
    }
}

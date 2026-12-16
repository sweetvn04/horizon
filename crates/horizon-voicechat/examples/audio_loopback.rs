//! Local loopback demo: Mic (cpal) -> RNNoise -> Opus encode -> JitterBuffer -> Opus decode -> Speaker.
//!
//! Run with: `cargo run --example audio_loopback -p horizon-voicechat`

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use horizon_voicechat::audio::capture::{MicCapture, list_input_devices};
use horizon_voicechat::audio::codec::{DEFAULT_BITRATE_BPS, VoiceDecoder, VoiceEncoder};
use horizon_voicechat::audio::dsp::{VoiceConfig, VoiceMode, VoiceProcessor};
use horizon_voicechat::audio::jitter::{JitterBuffer, PopOutcome};
use horizon_voicechat::audio::resample::MonoResampler;
use horizon_voicechat::{FRAME_SAMPLES, SAMPLE_RATE};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("Input devices: {:?}", list_input_devices());

    let mut mic = MicCapture::start(None)?;
    println!(
        "Opened mic '{}' ({} Hz, {} ch)",
        mic.device_name(),
        mic.input_sample_rate(),
        mic.input_channels()
    );

    let host = cpal::default_host();
    let out_dev = host
        .default_output_device()
        .ok_or("no default audio output device")?;
    let out_cfg = out_dev.default_output_config()?;
    let out_rate = out_cfg.sample_rate().0;
    let out_channels = out_cfg.channels() as usize;
    let out_format = out_cfg.sample_format();
    println!(
        "Opened speaker '{}' ({out_rate} Hz, {out_channels} ch, {out_format})",
        out_dev.name().unwrap_or_else(|_| "default".into())
    );

    let play_queue = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(
        out_rate as usize,
    )));
    let out_stream = match out_format {
        SampleFormat::F32 => {
            build_out::<f32>(&out_dev, &out_cfg.config(), out_channels, &play_queue)?
        }
        SampleFormat::I16 => {
            build_out::<i16>(&out_dev, &out_cfg.config(), out_channels, &play_queue)?
        }
        SampleFormat::U16 => {
            build_out::<u16>(&out_dev, &out_cfg.config(), out_channels, &play_queue)?
        }
        other => return Err(format!("unsupported output format: {other}").into()),
    };
    out_stream.play()?;

    let mut dsp = VoiceProcessor::new(VoiceConfig::default());
    let mut encoder = VoiceEncoder::new(DEFAULT_BITRATE_BPS)?;
    let mut decoder = VoiceDecoder::new()?;
    let mut jitter = JitterBuffer::default();
    let mut out_resampler = MonoResampler::new(SAMPLE_RATE, out_rate)?;
    let mut seq = 0u64;
    let mut decoded = [0.0f32; FRAME_SAMPLES];
    let mut resampled = Vec::with_capacity(FRAME_SAMPLES * 2);

    println!("Speaking loopback active for 15 seconds (speak into mic)...");
    let start = Instant::now();
    let mut last_print = Instant::now();

    while start.elapsed() < Duration::from_secs(15) {
        mic.drain_frames(|frame| {
            let processed = dsp.process(frame, VoiceMode::VoiceActivation, false, false);
            if processed.should_transmit
                && let Ok(pkt) = encoder.encode_vec(&processed.samples)
            {
                jitter.push(seq, pkt);
                seq += 1;
            }
            if last_print.elapsed() >= Duration::from_millis(500) {
                println!(
                    "level: {:6.1} dBFS | vad: {:5} | seq: {seq}",
                    processed.level_db, processed.speech_detected
                );
                last_print = Instant::now();
            }
        });

        loop {
            match jitter.pop() {
                PopOutcome::Ready(pkt) => {
                    if decoder.decode(&pkt, &mut decoded).is_ok() {
                        push_decoded(&decoded, &mut out_resampler, &mut resampled, &play_queue);
                    }
                }
                PopOutcome::Missing => {
                    if decoder.decode_plc(&mut decoded).is_ok() {
                        push_decoded(&decoded, &mut out_resampler, &mut resampled, &play_queue);
                    }
                }
                PopOutcome::Empty => break,
            }
        }

        std::thread::sleep(Duration::from_millis(5));
    }

    println!("Loopback finished.");
    Ok(())
}

fn push_decoded(
    decoded: &[f32; FRAME_SAMPLES],
    resampler: &mut MonoResampler,
    scratch: &mut Vec<f32>,
    queue: &Arc<Mutex<VecDeque<f32>>>,
) {
    scratch.clear();
    resampler.process(decoded, scratch);
    if let Ok(mut q) = queue.lock() {
        for &s in scratch.iter() {
            if q.len() < SAMPLE_RATE as usize {
                q.push_back(s);
            }
        }
    }
}

fn build_out<T>(
    device: &cpal::Device,
    cfg: &cpal::StreamConfig,
    channels: usize,
    queue: &Arc<Mutex<VecDeque<f32>>>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    let q = Arc::clone(queue);
    device.build_output_stream(
        cfg,
        move |data: &mut [T], _| {
            let mut guard = q.lock().ok();
            for frame in data.chunks_mut(channels) {
                let sample = guard
                    .as_deref_mut()
                    .and_then(VecDeque::pop_front)
                    .unwrap_or(0.0);
                let converted = T::from_sample(sample);
                for ch in frame {
                    *ch = converted;
                }
            }
        },
        |e| eprintln!("output error: {e}"),
        None,
    )
}

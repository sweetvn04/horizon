//! AES-128-GCM transport encryption matching Simple Voice Chat's `Secret.java`.

use std::fmt;

use aes_gcm::{
    Aes128Gcm,
    aead::{self, Aead, Generate, KeyInit},
};

/// Secret key byte length (AES-128).
pub const SECRET_LEN: usize = 16;
/// AES-GCM random IV byte length.
pub const IV_LEN: usize = 12;
/// AES-GCM authentication tag byte length (128-bit).
pub const TAG_LEN: usize = 16;

/// Errors returned by AES-128-GCM encryption/decryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    TooShort { len: usize },
    InvalidNonce,
    EncryptFailed,
    AuthFailed,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { len } => write!(
                f,
                "encrypted voice payload too short ({len} bytes, need at least {})",
                IV_LEN + TAG_LEN
            ),
            Self::InvalidNonce => f.write_str("invalid AES-GCM IV length"),
            Self::EncryptFailed => f.write_str("AES-128-GCM encryption failed"),
            Self::AuthFailed => f.write_str("AES-128-GCM authentication failed"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// Per-session 128-bit secret shared between Minecraft server and voice client.
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceSecret([u8; SECRET_LEN]);

impl fmt::Debug for VoiceSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VoiceSecret([REDACTED])")
    }
}

impl VoiceSecret {
    /// Wraps raw 16-byte AES-128 secret key bytes received from `voicechat:secret`.
    pub const fn new(bytes: [u8; SECRET_LEN]) -> Self {
        Self(bytes)
    }

    /// Generates a cryptographically random 128-bit secret (useful in tests).
    pub fn generate() -> Self {
        let key = aead::Key::<Aes128Gcm>::generate();
        let mut bytes = [0u8; SECRET_LEN];
        bytes.copy_from_slice(&key);
        Self(bytes)
    }

    /// Returns the raw 16-byte key.
    pub const fn as_bytes(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }

    /// Encrypts `plaintext` into `iv (12B) || ciphertext || tag (16B)` using a fresh random IV.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let nonce = aead::Nonce::<Aes128Gcm>::generate();
        let mut iv = [0u8; IV_LEN];
        iv.copy_from_slice(&nonce);
        self.encrypt_with_iv(iv, plaintext)
    }

    /// Deterministic encryption with an explicit 12-byte IV.
    pub fn encrypt_with_iv(
        &self,
        iv: [u8; IV_LEN],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let cipher = Aes128Gcm::new(&self.0.into());
        let nonce = aead::Nonce::<Aes128Gcm>::from(iv);
        let ciphertext = cipher
            .encrypt(&nonce, plaintext)
            .map_err(|_| CryptoError::EncryptFailed)?;
        let mut out = Vec::with_capacity(IV_LEN + ciphertext.len());
        out.extend_from_slice(&iv);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypts `iv (12B) || ciphertext || tag (16B)` and authenticates the 128-bit GCM tag.
    pub fn decrypt(&self, payload: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if payload.len() < IV_LEN + TAG_LEN {
            return Err(CryptoError::TooShort { len: payload.len() });
        }
        let (iv, ciphertext_and_tag) = payload.split_at(IV_LEN);
        let nonce =
            aead::Nonce::<Aes128Gcm>::try_from(iv).map_err(|_| CryptoError::InvalidNonce)?;
        let cipher = Aes128Gcm::new(&self.0.into());
        cipher
            .decrypt(&nonce, ciphertext_and_tag)
            .map_err(|_| CryptoError::AuthFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        let bytes = hex.as_bytes();
        assert_eq!(bytes.len() % 2, 0);
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let s = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(s, 16).unwrap()
            })
            .collect()
    }

    #[test]
    fn nist_aes128_gcm_empty_vector_matches_wire_format() {
        // NIST CAVP gcmEncryptExtIV128 vector #1 (matches Java AES/GCM/NoPadding with 128-bit tag).
        let key: [u8; 16] = decode_hex("11754cd72aec309bf52f7687212e8957")
            .try_into()
            .unwrap();
        let iv: [u8; 12] = decode_hex("3c819d9a9bed087615030b65").try_into().unwrap();
        let expected_tag = decode_hex("250327c674aaf477aef2675748cf6971");

        let secret = VoiceSecret::new(key);
        let encrypted = secret.encrypt_with_iv(iv, b"").unwrap();
        assert_eq!(&encrypted[..IV_LEN], &iv);
        assert_eq!(&encrypted[IV_LEN..], expected_tag.as_slice());

        let decrypted = secret.decrypt(&encrypted).unwrap();
        assert!(decrypted.is_empty());
    }

    #[test]
    fn nist_aes128_gcm_plaintext_vector_roundtrip() {
        let key: [u8; 16] = decode_hex("7fddb57453c241d03efbed3ac44e371c")
            .try_into()
            .unwrap();
        let iv: [u8; 12] = decode_hex("ee283a3fc75575e33efd4887").try_into().unwrap();
        let plaintext = decode_hex("d5de42b461646c255c87bdbc70280f0fb1736b16");

        let secret = VoiceSecret::new(key);
        let encrypted = secret.encrypt_with_iv(iv, &plaintext).unwrap();
        assert_eq!(encrypted.len(), IV_LEN + plaintext.len() + TAG_LEN);

        let decrypted = secret.decrypt(&encrypted).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn random_encrypt_produces_distinct_nonces_and_decrypts() {
        let secret = VoiceSecret::generate();
        let msg = b"\x05hello voicechat";
        let a = secret.encrypt(msg).unwrap();
        let b = secret.encrypt(msg).unwrap();
        assert_ne!(&a[..IV_LEN], &b[..IV_LEN]);
        assert_eq!(secret.decrypt(&a).unwrap(), msg);
        assert_eq!(secret.decrypt(&b).unwrap(), msg);
    }

    #[test]
    fn decrypt_rejects_short_tampered_or_wrong_key() {
        let secret = VoiceSecret::new([0x42; 16]);
        let wrong = VoiceSecret::new([0x24; 16]);
        let mut encrypted = secret.encrypt(b"audio frame").unwrap();

        assert_eq!(secret.decrypt(&encrypted), Ok(b"audio frame".to_vec()));
        assert_eq!(wrong.decrypt(&encrypted), Err(CryptoError::AuthFailed));

        assert_eq!(
            secret.decrypt(&encrypted[..IV_LEN + TAG_LEN - 1]),
            Err(CryptoError::TooShort {
                len: IV_LEN + TAG_LEN - 1
            })
        );

        let last = encrypted.len() - 1;
        encrypted[last] ^= 0x01;
        assert_eq!(secret.decrypt(&encrypted), Err(CryptoError::AuthFailed));
    }

    #[test]
    fn debug_redacts_secret_material() {
        let secret = VoiceSecret::new([0xAB; 16]);
        let dbg = format!("{secret:?}");
        assert!(!dbg.contains("171"));
        assert!(!dbg.contains("ab"));
        assert!(dbg.contains("REDACTED"));
    }
}

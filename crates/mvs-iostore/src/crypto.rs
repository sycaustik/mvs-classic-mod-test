//! AES-256 ECB decryption and player-local key parsing for UE5 IoStore containers. Keys are never bundled or
//! hardcoded; callers supply a key from the player's own relaunch install or environment.

use aes::Aes256;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::Engine;

use crate::{IoStoreError, Result};

/// A 256-bit AES key used for UE5 IoStore directory index and block decryption.
#[derive(Clone, PartialEq, Eq)]
pub struct AesKey(pub [u8; 32]);

impl std::fmt::Debug for AesKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AesKey([redacted])")
    }
}

impl AesKey {
    /// Parses a 32-byte key from hex (64 hex chars, optional `0x` prefix) or standard base64.
    pub fn parse(text: &str) -> Result<Self> {
        let s = text.trim();
        let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
        if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut key = [0u8; 32];
            for (i, slot) in key.iter_mut().enumerate() {
                *slot = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
                    .map_err(|_| IoStoreError::Crypto("invalid hex AES key".into()))?;
            }
            return Ok(AesKey(key));
        }
        let decoded = base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| {
            IoStoreError::Crypto("AES key must be 64 hex digits (optional 0x) or 32-byte base64".into())
        })?;
        let key: [u8; 32] = decoded.try_into().map_err(|v: Vec<u8>| {
            IoStoreError::Crypto(format!("base64 AES key decoded to {} bytes, expected 32", v.len()))
        })?;
        Ok(AesKey(key))
    }

    /// Reads an AES key from a text file (first non-empty, non-comment line).
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| IoStoreError::Io(path.to_path_buf(), e))?;
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .ok_or_else(|| IoStoreError::Crypto(format!("{}: no key found", path.display())))?;
        Self::parse(line)
    }

    /// Decrypts `buf` in place using AES-256 ECB (UE5 IoStore pads encrypted payloads to 16-byte multiples).
    pub fn decrypt_ecb(&self, buf: &mut [u8]) -> Result<()> {
        if !buf.len().is_multiple_of(16) {
            return Err(IoStoreError::Crypto(format!("encrypted payload size {} is not a multiple of 16", buf.len())));
        }
        let cipher = Aes256::new((&self.0).into());
        for chunk in buf.as_chunks_mut::<16>().0 {
            cipher.decrypt_block(chunk.into());
        }
        Ok(())
    }
}

/// Checks whether decrypted bytes look like the start of a UE5 `FIoDirectoryIndexResource` (`FString` mount point
/// such as `../../../` or `../../../MultiVersus/Content/`).
pub fn looks_like_directory_index(buf: &[u8]) -> bool {
    if buf.len() < 8 {
        return false;
    }
    let len = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if len <= 1 || len > 256 {
        return false;
    }
    let n = len as usize;
    if buf.len() < 4 + n || buf[4 + n - 1] != 0 {
        return false;
    }
    let s = &buf[4..4 + n - 1];
    s.iter().all(|&b| (0x20..=0x7E).contains(&b)) && (s.contains(&b'/') || s.contains(&b'.'))
}

#[cfg(test)]
mod tests {
    use aes::cipher::BlockEncrypt;

    use super::*;

    #[test]
    fn parse_hex_and_base64_keys() {
        let raw = [0x42u8; 32];
        let hex = "0x".to_owned() + &"42".repeat(32);
        assert_eq!(AesKey::parse(&hex).unwrap().0, raw);
        assert_eq!(AesKey::parse(&"42".repeat(32)).unwrap().0, raw);
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
        assert_eq!(AesKey::parse(&b64).unwrap().0, raw);
        assert!(AesKey::parse("not-a-key").is_err());
    }

    #[test]
    fn ecb_roundtrip_and_directory_index_probe() {
        let key = AesKey([0x11u8; 32]);
        let mut plain = vec![0u8; 32];
        // FString "../../../\0" (len = 10)
        plain[0..4].copy_from_slice(&10i32.to_le_bytes());
        plain[4..14].copy_from_slice(b"../../../\0");
        assert!(looks_like_directory_index(&plain));

        let cipher = Aes256::new((&key.0).into());
        let mut enc = plain.clone();
        for chunk in enc.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(chunk.into());
        }
        assert!(!looks_like_directory_index(&enc));
        key.decrypt_ecb(&mut enc).unwrap();
        assert_eq!(enc, plain);
        assert!(looks_like_directory_index(&enc));
    }
}

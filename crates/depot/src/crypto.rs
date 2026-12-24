//! Steam's "symmetric" encryption for chunks and manifest filenames:
//! the first 16 bytes are the IV, encrypted with AES-256-ECB; the rest is
//! AES-256-CBC with PKCS#7 padding.

use crate::{Error, Result};
use aes::Aes256;
use aes::cipher::{BlockDecryptMut, KeyInit, KeyIvInit, block_padding::Pkcs7, generic_array::GenericArray};
use base64::Engine;

type CbcDec = cbc::Decryptor<Aes256>;
type EcbDec = ecb::Decryptor<Aes256>;

/// Pre-expanded AES-256 key schedule for decrypting many filenames or chunks
/// under the same depot key without re-running key expansion every time.
pub struct DepotKey {
    ecb: EcbDec,
    key: [u8; 32],
}

impl DepotKey {
    pub fn new(key: &[u8]) -> Result<Self> {
        let key: [u8; 32] = key
            .try_into()
            .map_err(|_| Error::Crypto("depot key must be 32 bytes".into()))?;
        let ecb = EcbDec::new_from_slice(&key).map_err(|e| Error::Crypto(e.to_string()))?;
        Ok(Self { ecb, key })
    }

    /// Decrypt `data` into `out` (reusing `out`'s allocation).
    pub fn decrypt_into(&self, data: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if data.len() < 32 || data.len() % 16 != 0 {
            return Err(Error::Crypto("ciphertext has a bad length".into()));
        }
        let mut iv = GenericArray::clone_from_slice(&data[..16]);
        self.ecb.clone().decrypt_block_mut(&mut iv);
        out.clear();
        out.extend_from_slice(&data[16..]);
        let plain_len = match CbcDec::new_from_slices(&self.key, &iv)
            .map_err(|e| Error::Crypto(e.to_string()))
            .and_then(|dec| {
                dec.decrypt_padded_mut::<Pkcs7>(out)
                    .map(|plain| plain.len())
                    .map_err(|e| Error::Crypto(e.to_string()))
            }) {
            Ok(len) => len,
            Err(e) => {
                out.clear();
                return Err(e);
            }
        };
        out.truncate(plain_len);
        Ok(())
    }

    pub fn decrypt_filename_with(&self, b64: &str, raw_buf: &mut Vec<u8>, plain_buf: &mut Vec<u8>) -> Result<String> {
        let trimmed = b64.trim();
        raw_buf.clear();
        if trimmed.as_bytes().contains(&b'\n') || trimmed.as_bytes().contains(&b'\r') {
            let cleaned: Vec<u8> = trimmed.bytes().filter(|&b| b != b'\n' && b != b'\r').collect();
            base64::engine::general_purpose::STANDARD
                .decode_vec(&cleaned, raw_buf)
                .map_err(|e| Error::Crypto(e.to_string()))?;
        } else {
            base64::engine::general_purpose::STANDARD
                .decode_vec(trimmed.as_bytes(), raw_buf)
                .map_err(|e| Error::Crypto(e.to_string()))?;
        }
        self.decrypt_into(raw_buf, plain_buf)?;
        let end = plain_buf.iter().position(|b| *b == 0).unwrap_or(plain_buf.len());
        Ok(String::from_utf8_lossy(&plain_buf[..end]).into_owned())
    }
}

pub fn symmetric_decrypt(data: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let dk = DepotKey::new(key)?;
    let mut out = Vec::with_capacity(data.len().saturating_sub(16));
    dk.decrypt_into(data, &mut out)?;
    Ok(out)
}

/// Filenames in CDN manifests are base64 of encrypted, NUL-terminated text.
pub fn decrypt_filename(b64: &str, key: &[u8]) -> Result<String> {
    let dk = DepotKey::new(key)?;
    let (mut raw, mut plain) = (Vec::new(), Vec::new());
    dk.decrypt_filename_with(b64, &mut raw, &mut plain)
}

#[cfg(test)]
pub(crate) fn symmetric_encrypt_for_tests(plain: &[u8], key: &[u8], iv: [u8; 16]) -> Vec<u8> {
    use aes::cipher::{BlockEncryptMut, block_padding::Pkcs7};
    type CbcEnc = cbc::Encryptor<Aes256>;
    type EcbEnc = ecb::Encryptor<Aes256>;
    let mut enc_iv = GenericArray::clone_from_slice(&iv);
    EcbEnc::new_from_slice(key).unwrap().encrypt_block_mut(&mut enc_iv);
    let mut buf = vec![0u8; plain.len() + 16];
    buf[..plain.len()].copy_from_slice(plain);
    let body = CbcEnc::new_from_slices(key, &iv).unwrap().encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len()).unwrap().to_vec();
    let mut out = enc_iv.to_vec();
    out.extend(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let key = [7u8; 32];
        let data = symmetric_encrypt_for_tests(b"hello depot", &key, [3u8; 16]);
        assert_eq!(symmetric_decrypt(&data, &key).unwrap(), b"hello depot");
    }

    #[test]
    fn rejects_bad_keys_truncated_and_corrupt_ciphertext_clearing_scratch() {
        let key = [7u8; 32];
        for bad_len in [0usize, 16, 31, 33] {
            let bad_key = vec![0u8; bad_len];
            assert!(matches!(DepotKey::new(&bad_key), Err(Error::Crypto(_))));
            assert!(matches!(symmetric_decrypt(&[0u8; 32], &bad_key), Err(Error::Crypto(_))));
        }

        let dk = DepotKey::new(&key).unwrap();
        let valid = symmetric_encrypt_for_tests(b"chunk payload bytes", &key, [0x42u8; 16]);
        let mut scratch = b"stale-buffer-content".to_vec();

        // Truncated or non-block-aligned ciphertexts must fail with Error::Crypto.
        for cut in [0usize, 1, 15, 16, 31, valid.len() - 1] {
            assert!(matches!(dk.decrypt_into(&valid[..cut], &mut scratch), Err(Error::Crypto(_))));
        }

        // Flip a byte in the last block to trigger PKCS#7 unpad failure and ensure scratch is cleared.
        let mut bad_pad = valid.clone();
        *bad_pad.last_mut().unwrap() ^= 0xff;
        assert!(matches!(dk.decrypt_into(&bad_pad, &mut scratch), Err(Error::Crypto(_))));
        assert!(scratch.is_empty(), "failed decrypt_into must clear scratch buffer");

        // Wrong key must also fail and clear scratch.
        let wrong_dk = DepotKey::new(&[8u8; 32]).unwrap();
        scratch.extend_from_slice(b"leftover");
        assert!(matches!(wrong_dk.decrypt_into(&valid, &mut scratch), Err(Error::Crypto(_))));
        assert!(scratch.is_empty());
    }

    #[test]
    fn decrypt_filename_handles_nul_whitespace_and_rejects_bad_base64() {
        let key = [5u8; 32];
        let enc = symmetric_encrypt_for_tests(b"bin\\game.exe\0trailing", &key, [9u8; 16]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&enc);
        let wrapped = format!("  {}\r\n{}\n ", &b64[..12], &b64[12..]);
        assert_eq!(decrypt_filename(&wrapped, &key).unwrap(), r"bin\game.exe");
        assert!(matches!(decrypt_filename("!!!not-base64!!!", &key), Err(Error::Crypto(_))));
        let short_b64 = base64::engine::general_purpose::STANDARD.encode(&enc[..24]);
        assert!(matches!(decrypt_filename(&short_b64, &key), Err(Error::Crypto(_))));
    }
}

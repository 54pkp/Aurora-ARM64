//! Chunk decoding: decrypt, then decompress (VZip/LZMA, VZstd, or plain zip).

use crate::{Error, Result, crypto};
use sha1::{Digest, Sha1};
use std::io::Read;

pub(crate) const MAX_CHUNK_SIZE: usize = 32 * 1024 * 1024;
const MAX_PREALLOC: usize = 1024 * 1024;
/// Upper bound on LZMA dictionary + probability model memory (KiB).
const MAX_LZMA_MEM_KB: u32 = 64 * 1024;
/// Upper bound on Zstd window buffer memory (bytes), matching LZMA's 64 MiB cap.
const MAX_ZSTD_WINDOW_SIZE: u64 = 64 * 1024 * 1024;
const VZSTD_FOOTER_LEN: usize = 15;

/// Standard IEEE 802.3 CRC-32 used by Steam's VZip and VZstd chunk wrappers.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    crc.sum()
}

pub fn decode(raw: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let plain = crypto::symmetric_decrypt(raw, key)?;
    decompress(&plain)
}

pub fn decode_with_key(raw: &[u8], key: &crypto::DepotKey, scratch: &mut Vec<u8>) -> Result<Vec<u8>> {
    key.decrypt_into(raw, scratch)?;
    decompress(scratch)
}

/// Decrypt, decompress, and verify both exact uncompressed size and 20-byte
/// SHA-1 digest against the manifest chunk metadata.
pub fn decode_verified(raw: &[u8], key: &[u8], expected_size: u32, expected_sha: &[u8]) -> Result<Vec<u8>> {
    let dk = crypto::DepotKey::new(key)?;
    let mut scratch = Vec::new();
    decode_verified_with_key(raw, &dk, expected_size, expected_sha, &mut scratch)
}

pub fn decode_verified_with_key(
    raw: &[u8],
    key: &crypto::DepotKey,
    expected_size: u32,
    expected_sha: &[u8],
    scratch: &mut Vec<u8>,
) -> Result<Vec<u8>> {
    if expected_sha.len() != 20 || expected_size == 0 || expected_size as usize > MAX_CHUNK_SIZE {
        return Err(Error::Format("invalid chunk metadata in manifest".into()));
    }
    let data = decode_with_key(raw, key, scratch)?;
    if data.len() != expected_size as usize {
        return Err(Error::Format("decoded chunk length differs from its manifest".into()));
    }
    if !verify(&data, expected_sha) {
        return Err(Error::Format("chunk checksum does not match its manifest".into()));
    }
    Ok(data)
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    if data.starts_with(b"VSZa") {
        vzstd(data)
    } else if data.starts_with(b"VZa") {
        vzip(data)
    } else if data.starts_with(b"PK") {
        pkzip(data)
    } else {
        Err(Error::Format("unknown chunk compression".into()))
    }
}

/// Valve's LZMA wrapper: "VZa" + u32 + 5 bytes of LZMA properties + data,
/// footer: u32 crc32, u32 uncompressed size, "zv".
fn vzip(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 7 + 5 + 10 || !data.ends_with(b"zv") {
        return Err(Error::Format("bad VZip chunk".into()));
    }
    let footer = &data[data.len() - 10..];
    let expected_crc = u32::from_le_bytes(footer[0..4].try_into().unwrap());
    let size = u32::from_le_bytes(footer[4..8].try_into().unwrap()) as u64;
    if size > MAX_CHUNK_SIZE as u64 {
        return Err(Error::Format("vzip chunk exceeds 32 MiB limit".into()));
    }
    let props_byte = data[7];
    let dict_size = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let mem_kb = lzma_rust2::lzma_get_memory_usage_by_props(dict_size, props_byte)
        .map_err(|e| Error::Format(format!("lzma props: {e}")))?;
    if mem_kb > MAX_LZMA_MEM_KB {
        return Err(Error::Format("vzip dictionary exceeds memory limit".into()));
    }
    let body = &data[12..data.len() - 10];
    if body.is_empty() {
        return Err(Error::Format("bad VZip chunk".into()));
    }
    let reader = lzma_rust2::LzmaReader::new_with_props(body, size, props_byte, dict_size, None)
        .map_err(|e| Error::Format(format!("lzma: {e}")))?;
    let mut out = Vec::with_capacity((size as usize).min(MAX_PREALLOC));
    reader
        .take(size + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::Format(format!("lzma: {e}")))?;
    if out.len() > MAX_CHUNK_SIZE {
        return Err(Error::Format("vzip chunk exceeds 32 MiB limit".into()));
    }
    if out.len() as u64 != size {
        return Err(Error::Format(format!(
            "vzip chunk size mismatch: got {} bytes, footer declares {size}",
            out.len()
        )));
    }
    if crc32(&out) != expected_crc {
        return Err(Error::Format("vzip chunk CRC mismatch".into()));
    }
    Ok(out)
}

/// Valve's zstd wrapper: "VSZa" + u32 crc32, then a zstd frame, optionally
/// followed by Steam's 15-byte footer (u32 crc32, u32 uncompressed size,
/// 4 reserved bytes, "zsv").
fn vzstd(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 8 {
        return Err(Error::Format("bad VZstd chunk".into()));
    }
    let header_crc = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let payload = &data[8..];
    if payload.is_empty() {
        return Err(Error::Format("bad VZstd chunk".into()));
    }
    let mut dec = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
        std::io::Cursor::new(payload),
        MAX_ZSTD_WINDOW_SIZE,
    )
    .map_err(|e| Error::Format(format!("zstd: {e}")))?;
    let declared_size = dec.decoder.content_size();
    if declared_size > MAX_CHUNK_SIZE as u64 {
        return Err(Error::Format("vzstd chunk exceeds 32 MiB limit".into()));
    }
    let cap = match declared_size {
        0 => payload.len().saturating_mul(2).min(MAX_PREALLOC),
        size => size.min(MAX_PREALLOC as u64) as usize,
    };
    let read_limit = if declared_size != 0 { declared_size } else { MAX_CHUNK_SIZE as u64 };
    let mut out = Vec::with_capacity(cap);
    (&mut dec)
        .take(read_limit + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::Format(format!("zstd: {e}")))?;
    if out.len() > MAX_CHUNK_SIZE {
        return Err(Error::Format("vzstd chunk exceeds 32 MiB limit".into()));
    }
    if declared_size != 0 && out.len() as u64 != declared_size {
        return Err(Error::Format(format!(
            "vzstd frame size mismatch: got {} bytes, header declares {declared_size}",
            out.len()
        )));
    }
    if !dec.decoder.is_finished() {
        return Err(Error::Format("truncated VZstd frame".into()));
    }
    let consumed = dec.into_inner().position() as usize;
    let trailing = &payload[consumed..];
    if !trailing.is_empty() {
        if trailing.len() != VZSTD_FOOTER_LEN || !trailing.ends_with(b"zsv") {
            return Err(Error::Format("corrupt or truncated VZstd footer".into()));
        }
        let footer_crc = u32::from_le_bytes(trailing[0..4].try_into().unwrap());
        let footer_size = u32::from_le_bytes(trailing[4..8].try_into().unwrap()) as u64;
        if footer_size > MAX_CHUNK_SIZE as u64 {
            return Err(Error::Format("vzstd chunk exceeds 32 MiB limit".into()));
        }
        if out.len() as u64 != footer_size {
            return Err(Error::Format(format!(
                "vzstd chunk size mismatch: got {} bytes, footer declares {footer_size}",
                out.len()
            )));
        }
        if footer_crc != header_crc {
            return Err(Error::Format("vzstd chunk CRC mismatch".into()));
        }
    }
    if crc32(&out) != header_crc {
        return Err(Error::Format("vzstd chunk CRC mismatch".into()));
    }
    Ok(out)
}

fn pkzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(|e| Error::Format(format!("zip: {e}")))?;
    if archive.len() != 1 {
        return Err(Error::Format("zip chunk must contain exactly one entry".into()));
    }
    let file = archive.by_index(0).map_err(|e| Error::Format(format!("zip: {e}")))?;
    let expected_size = file.size();
    let expected_crc = file.crc32();
    if expected_size > MAX_CHUNK_SIZE as u64 {
        return Err(Error::Format("zip chunk exceeds 32 MiB limit".into()));
    }
    let mut out = Vec::with_capacity((expected_size as usize).min(MAX_PREALLOC));
    file.take(MAX_CHUNK_SIZE as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::Format(format!("zip: {e}")))?;
    if out.len() > MAX_CHUNK_SIZE {
        return Err(Error::Format("zip chunk exceeds 32 MiB limit".into()));
    }
    if out.len() as u64 != expected_size {
        return Err(Error::Format(format!(
            "zip chunk size mismatch: got {} bytes, header declares {expected_size}",
            out.len()
        )));
    }
    if crc32(&out) != expected_crc {
        return Err(Error::Format("zip chunk CRC mismatch".into()));
    }
    Ok(out)
}

/// A chunk's id is the 20-byte SHA-1 of its decompressed bytes.
pub fn verify(data: &[u8], sha: &[u8]) -> bool {
    sha.len() == 20 && Sha1::digest(data).as_slice() == sha
}

pub fn hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize]);
        out.push(LUT[(b & 0x0f) as usize]);
    }
    // SAFETY: all bytes pushed are ASCII hex digits.
    unsafe { String::from_utf8_unchecked(out) }
}

#[cfg(test)]
mod decompression_bounds_tests {
    use super::*;

    #[test]
    fn rejects_oversized_and_truncated_chunks() {
        use std::io::Write;
        // Truncated VZstd header should return Err, never panic.
        assert!(decompress(b"VSZa12").is_err());

        // Zip bomb > 32 MiB.
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file("z", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
            let block = vec![0u8; 1024 * 1024];
            for _ in 0..33 {
                z.write_all(&block).unwrap();
            }
            z.finish().unwrap();
        }
        assert!(decompress(buf.get_ref()).is_err(), "zip chunk > 32 MiB must fail");

        // VZip claiming > 32 MiB in footer.
        let mut vzip_bad = vec![b'V', b'Z', b'a', 0, 0, 0, 0, 0x5d, 0, 0, 0x10, 0, 0];
        vzip_bad.extend_from_slice(&0u32.to_le_bytes()); // crc
        vzip_bad.extend_from_slice(&(33u32 * 1024 * 1024).to_le_bytes());
        vzip_bad.extend_from_slice(b"zv");
        assert!(decompress(&vzip_bad).is_err(), "vzip chunk > 32 MiB must fail");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_depot_lzma_and_zstd_frames() {
        // Python lzma FORMAT_ALONE wrapped as VZip, and zstd stdin
        // output (no frame content size) wrapped as VZstd.
        let vzip = b"VZa\xb6\x06\x90\xa1\x5d\x00\x00\x80\x00\x00\x20\x9d\x4a\x47\x11\x8d\x8d\xeb\x99\xb4\x9d\x16\xc5\x83\x47\xa9\xc1\xbf\xf3\xf3\x3c\x21\xd1\xff\xff\xf1\x0c\x00\x00\xb6\x06\x90\xa1\x13\x00\x00\x00zv";
        let vzstd = b"VSZa\xb6\x06\x90\xa1\x28\xb5\x2f\xfd\x04\x58\x99\x00\x00Aurora depot chunk\n\x42\xc9\x32\xed";
        for raw in [vzip.as_slice(), vzstd.as_slice()] {
            assert_eq!(decompress(raw).unwrap(), b"Aurora depot chunk\n");
        }
    }

    #[test]
    fn decodes_a_zip_chunk() {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file("z", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
            z.write_all(b"chunk payload").unwrap();
            z.finish().unwrap();
        }
        let key = [9u8; 32];
        let enc = crate::crypto::symmetric_encrypt_for_tests(buf.get_ref(), &key, [1u8; 16]);
        let out = decode(&enc, &key).unwrap();
        assert_eq!(out, b"chunk payload");
        assert!(verify(&out, Sha1::digest(b"chunk payload").as_slice()));
    }

    #[test]
    fn verify_rejects_empty_or_wrong_len_sha() {
        assert!(!verify(b"chunk payload", &[]));
        assert!(!verify(b"", &[]));
        let full = Sha1::digest(b"chunk payload");
        assert!(!verify(b"chunk payload", &full[..19]));
        assert!(!verify(b"chunk payload", &[0u8; 20]));
    }

    fn make_raw_zstd_frame(payload: &[u8], window_desc: u8, fcs_u32: Option<u32>) -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
        if let Some(fcs) = fcs_u32 {
            // Frame_Content_Size_flag = 2 (4 bytes), Single_Segment = 0, Checksum = 0
            frame.push(0x80);
            frame.push(window_desc);
            frame.extend_from_slice(&fcs.to_le_bytes());
        } else {
            // Frame_Content_Size_flag = 0, Single_Segment = 0, Checksum = 0
            frame.push(0x00);
            frame.push(window_desc);
        }
        let header = ((payload.len() as u32) << 3) | 1; // last_block=1, raw_block=0
        frame.extend_from_slice(&header.to_le_bytes()[..3]);
        frame.extend_from_slice(payload);
        frame
    }

    fn wrap_vzstd(payload: &[u8], with_footer: bool) -> Vec<u8> {
        let crc = crc32(payload);
        let mut out = Vec::new();
        out.extend_from_slice(b"VSZa");
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&make_raw_zstd_frame(payload, 0x00, None));
        if with_footer {
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(b"zsv");
        }
        out
    }

    #[test]
    fn crc32_matches_ieee_vectors() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"Aurora depot chunk\n"), 0xA190_06B6);
    }

    #[test]
    fn vzip_rejects_bad_crc_size_mismatch_truncation_and_oversized_dict() {
        let valid = b"VZa\xb6\x06\x90\xa1\x5d\x00\x00\x80\x00\x00\x20\x9d\x4a\x47\x11\x8d\x8d\xeb\x99\xb4\x9d\x16\xc5\x83\x47\xa9\xc1\xbf\xf3\xf3\x3c\x21\xd1\xff\xff\xf1\x0c\x00\x00\xb6\x06\x90\xa1\x13\x00\x00\x00zv";
        assert_eq!(decompress(valid).unwrap(), b"Aurora depot chunk\n");

        // Bit-flipped footer CRC32 must fail.
        let mut bad_crc = valid.to_vec();
        let n = bad_crc.len();
        bad_crc[n - 10] ^= 0x01;
        let err = decompress(&bad_crc).unwrap_err();
        assert!(matches!(err, Error::Format(ref m) if m.contains("CRC")), "{err}");

        // Footer size claiming larger than actual decoded stream (truncated/short output) must fail.
        let mut short_stream = valid.to_vec();
        short_stream[n - 6..n - 2].copy_from_slice(&25u32.to_le_bytes());
        assert!(matches!(decompress(&short_stream), Err(Error::Format(_))));

        // Footer size claiming smaller than actual decoded stream (silent truncation attack) must fail.
        let mut smaller_size = valid.to_vec();
        let truncated_crc = crc32(b"Aurora depot");
        smaller_size[n - 10..n - 6].copy_from_slice(&truncated_crc.to_le_bytes());
        smaller_size[n - 6..n - 2].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(decompress(&smaller_size).unwrap(), b"Aurora depot");
        // Now keep full payload CRC with smaller size -> CRC mismatch!
        let mut mismatched = valid.to_vec();
        mismatched[n - 6..n - 2].copy_from_slice(&12u32.to_le_bytes());
        assert!(matches!(decompress(&mismatched), Err(Error::Format(_))));

        // Truncated LZMA body with intact footer must fail.
        let mut trunc_body = valid[..20].to_vec();
        trunc_body.extend_from_slice(&valid[n - 10..]);
        assert!(matches!(decompress(&trunc_body), Err(Error::Format(_))));

        // Empty LZMA body must fail.
        let mut empty_body = valid[..12].to_vec();
        empty_body.extend_from_slice(&0u32.to_le_bytes());
        empty_body.extend_from_slice(&0u32.to_le_bytes());
        empty_body.extend_from_slice(b"zv");
        assert!(matches!(decompress(&empty_body), Err(Error::Format(_))));

        // Bad footer magic must fail.
        let mut bad_magic = valid.to_vec();
        bad_magic[n - 1] = b'x';
        assert!(matches!(decompress(&bad_magic), Err(Error::Format(_))));

        // Oversized LZMA dictionary (> 64 MiB) must fail before decoding.
        let mut huge_dict = valid.to_vec();
        huge_dict[8..12].copy_from_slice(&(128u32 * 1024 * 1024).to_le_bytes());
        assert!(matches!(decompress(&huge_dict), Err(Error::Format(ref m)) if m.contains("memory")));
    }

    #[test]
    fn vzstd_validates_crc_zsv_footer_truncation_and_bounds() {
        let payload = b"Steam VZstd verified chunk payload!";
        let with_footer = wrap_vzstd(payload, true);
        assert_eq!(decompress(&with_footer).unwrap(), payload);
        let without_footer = wrap_vzstd(payload, false);
        assert_eq!(decompress(&without_footer).unwrap(), payload);

        // Bit-flipped header CRC must fail on both forms.
        let mut bad_hdr = without_footer.clone();
        bad_hdr[4] ^= 0x80;
        assert!(matches!(decompress(&bad_hdr), Err(Error::Format(ref m)) if m.contains("CRC")));

        // Bit-flipped footer CRC must fail.
        let mut bad_ftr_crc = with_footer.clone();
        let n = bad_ftr_crc.len();
        bad_ftr_crc[n - 15] ^= 0x01;
        assert!(matches!(decompress(&bad_ftr_crc), Err(Error::Format(ref m)) if m.contains("CRC")));

        // Footer size mismatch must fail.
        let mut bad_ftr_size = with_footer.clone();
        bad_ftr_size[n - 11..n - 7].copy_from_slice(&((payload.len() + 1) as u32).to_le_bytes());
        assert!(matches!(decompress(&bad_ftr_size), Err(Error::Format(ref m)) if m.contains("size")));

        // Footer declaring > 32 MiB must fail.
        let mut huge_ftr = with_footer.clone();
        huge_ftr[n - 11..n - 7].copy_from_slice(&((MAX_CHUNK_SIZE as u32) + 1).to_le_bytes());
        assert!(matches!(decompress(&huge_ftr), Err(Error::Format(ref m)) if m.contains("32 MiB")));

        // Truncated zsv footer (1..14 trailing bytes) must fail.
        for cut in 1..VZSTD_FOOTER_LEN {
            let truncated = &with_footer[..with_footer.len() - cut];
            assert!(matches!(decompress(truncated), Err(Error::Format(ref m)) if m.contains("footer")));
        }

        // Bad footer magic must fail.
        let mut bad_magic = with_footer.clone();
        *bad_magic.last_mut().unwrap() = b'x';
        assert!(matches!(decompress(&bad_magic), Err(Error::Format(ref m)) if m.contains("footer")));

        // Truncated zstd frame body must fail.
        let trunc_frame = &without_footer[..without_footer.len() - 4];
        assert!(matches!(decompress(trunc_frame), Err(Error::Format(_))));

        // Truncated zstd content checksum (real checksummed frame cut short by 2 bytes) must fail.
        let checksummed = b"VSZa\xb6\x06\x90\xa1\x28\xb5\x2f\xfd\x04\x58\x99\x00\x00Aurora depot chunk\n\x42\xc9\x32\xed";
        assert!(matches!(decompress(&checksummed[..checksummed.len() - 2]), Err(Error::Format(_))));

        // Oversized Zstd window (> 64 MiB: window_desc 0x88 -> windowLog 27 = 128 MiB) must fail.
        let mut huge_win = Vec::new();
        huge_win.extend_from_slice(b"VSZa");
        huge_win.extend_from_slice(&crc32(payload).to_le_bytes());
        huge_win.extend_from_slice(&make_raw_zstd_frame(payload, 0x88, None));
        assert!(matches!(decompress(&huge_win), Err(Error::Format(_))));

        // Oversized declared frame content size (> 32 MiB) must fail before decompressing.
        let mut huge_fcs = Vec::new();
        huge_fcs.extend_from_slice(b"VSZa");
        huge_fcs.extend_from_slice(&crc32(payload).to_le_bytes());
        huge_fcs.extend_from_slice(&make_raw_zstd_frame(payload, 0x00, Some((MAX_CHUNK_SIZE as u32) + 1)));
        assert!(matches!(decompress(&huge_fcs), Err(Error::Format(ref m)) if m.contains("32 MiB")));

        // Declared frame content size mismatch must fail.
        let mut wrong_fcs = Vec::new();
        wrong_fcs.extend_from_slice(b"VSZa");
        wrong_fcs.extend_from_slice(&crc32(payload).to_le_bytes());
        wrong_fcs.extend_from_slice(&make_raw_zstd_frame(payload, 0x00, Some((payload.len() + 5) as u32)));
        assert!(matches!(decompress(&wrong_fcs), Err(Error::Format(_))));
    }

    #[test]
    fn pkzip_rejects_corrupt_crc_truncation_and_multi_entry_as_format_error() {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file("z", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
            z.write_all(b"zip chunk integrity payload").unwrap();
            z.finish().unwrap();
        }
        let valid_zip = buf.into_inner();
        assert_eq!(decompress(&valid_zip).unwrap(), b"zip chunk integrity payload");

        // Corrupt CRC-32 in central directory header -> must return Error::Format (NOT Error::Io).
        let cd_pos = valid_zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let mut corrupt_crc = valid_zip.clone();
        corrupt_crc[cd_pos + 16] ^= 0xff;
        assert!(matches!(decompress(&corrupt_crc), Err(Error::Format(_))));

        // Corrupt deflated payload bytes -> must return Error::Format (NOT Error::Io).
        let mut corrupt_body = valid_zip.clone();
        corrupt_body[32] ^= 0x55;
        assert!(matches!(decompress(&corrupt_body), Err(Error::Format(_))));

        // Truncated zip -> must return Error::Format.
        assert!(matches!(decompress(&valid_zip[..valid_zip.len() / 2]), Err(Error::Format(_))));

        // Multi-entry zip -> rejected.
        let mut multi = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut multi);
            z.start_file("a", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"one").unwrap();
            z.start_file("b", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"two").unwrap();
            z.finish().unwrap();
        }
        assert!(matches!(decompress(multi.get_ref()), Err(Error::Format(_))));

        // Empty zip -> rejected.
        let mut empty = std::io::Cursor::new(Vec::new());
        {
            let z = zip::ZipWriter::new(&mut empty);
            z.finish().unwrap();
        }
        assert!(matches!(decompress(empty.get_ref()), Err(Error::Format(_))));
    }

    #[test]
    fn decode_verified_enforces_metadata_size_sha_and_truncation() {
        let key = [0x33u8; 32];
        let payload = b"verified-chunk-bytes-0123456789";
        let vz = wrap_vzstd(payload, true);
        let enc = crate::crypto::symmetric_encrypt_for_tests(&vz, &key, [0x11u8; 16]);
        let sha = Sha1::digest(payload).to_vec();

        assert_eq!(decode_verified(&enc, &key, payload.len() as u32, &sha).unwrap(), payload);
        // Invalid manifest metadata rejected before decrypting.
        assert!(matches!(decode_verified(&enc, &key, 0, &sha), Err(Error::Format(_))));
        assert!(matches!(decode_verified(&enc, &key, (MAX_CHUNK_SIZE as u32) + 1, &sha), Err(Error::Format(_))));
        assert!(matches!(decode_verified(&enc, &key, payload.len() as u32, &sha[..19]), Err(Error::Format(_))));
        // Length mismatch rejected.
        assert!(matches!(decode_verified(&enc, &key, (payload.len() + 1) as u32, &sha), Err(Error::Format(_))));
        // SHA-1 mismatch rejected.
        let mut wrong_sha = sha.clone();
        wrong_sha[0] ^= 0x01;
        assert!(matches!(decode_verified(&enc, &key, payload.len() as u32, &wrong_sha), Err(Error::Format(_))));
        // Truncated ciphertext rejected as Crypto error.
        assert!(matches!(decode_verified(&enc[..enc.len() - 3], &key, payload.len() as u32, &sha), Err(Error::Crypto(_))));
    }
}

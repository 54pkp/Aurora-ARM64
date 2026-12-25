//! Offline content checks for a single regular manifest entry.
//! The caller supplies an independently trusted manifest and a stable stream
//! from byte zero. These checks grant no permission to resume, replace or delete.
use super::FileEntry;
use crate::{Error, Result, chunk::MAX_CHUNK_SIZE};
use sha1::{Digest, Sha1};
use std::io::{ErrorKind, Read};

/// SteamPipe's sentinel for an empty regular file, not a wildcard digest.
pub const ZERO_SHA1: [u8; 20] = [0; 20];
pub const EMPTY_SHA1: [u8; 20] = [
    0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55,
    0xbf, 0xef, 0x95, 0x60, 0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09,
];

/// Compare a computed SHA-1 against the manifest's whole-file digest.
/// Callers must independently prove regular-file layout and exact byte length,
/// including EOF. Only zero-byte files accept the SteamPipe sentinel; the
/// canonical SHA-1 of empty input is also valid for legacy/synthetic manifests.
pub fn file_digest_matches(size: u64, expected_sha: &[u8], actual_sha: &[u8; 20]) -> bool {
    if expected_sha.len() != 20 {
        return false;
    }
    if size == 0 {
        actual_sha == &EMPTY_SHA1 && (expected_sha == ZERO_SHA1 || expected_sha == EMPTY_SHA1)
    } else {
        expected_sha != ZERO_SHA1 && actual_sha.as_slice() == expected_sha
    }
}

/// Check complete, ordered coverage before any allocation or input.
pub fn verify_layout(entry: &FileEntry) -> Result<()> {
    if entry.directory || entry.link.is_some() || entry.sha.len() != 20 {
        return Err(Error::Format("expected a regular file with a SHA-1 digest".into()));
    }
    if entry.size == 0 && (!entry.chunks.is_empty()
        || !file_digest_matches(0, &entry.sha, &EMPTY_SHA1))
    {
        return Err(Error::Format("invalid empty file layout or digest".into()));
    }
    let mut end = 0u64;
    for part in &entry.chunks {
        if part.sha.len() != 20 || part.size == 0 || u64::from(part.size) > MAX_CHUNK_SIZE as u64
            || part.offset != end
        {
            return Err(Error::Format("invalid or noncontiguous file chunks".into()));
        }
        end = end.checked_add(u64::from(part.size))
            .filter(|&n| n <= entry.size)
            .ok_or_else(|| Error::Format("chunk outside file".into()))?;
    }
    if end != entry.size {
        return Err(Error::Format("incomplete file chunk coverage".into()));
    }
    Ok(())
}

/// Verify both levels of hashes and the exact length, with bounded memory.
/// Do not pass a stream artificially limited to the expected size.
pub fn verify_contents(entry: &FileEntry, mut source: impl Read) -> Result<()> {
    verify_layout(entry)?;
    let mut whole = Sha1::new();
    let mut buffer = [0u8; 32 * 1024];
    for part in &entry.chunks {
        let mut digest = Sha1::new();
        let mut remaining = part.size as usize;
        while remaining != 0 {
            let n = remaining.min(buffer.len());
            source.read_exact(&mut buffer[..n])?;
            digest.update(&buffer[..n]);
            whole.update(&buffer[..n]);
            remaining -= n;
        }
        if digest.finalize().as_slice() != part.sha.as_slice() {
            return Err(Error::Format("chunk digest mismatch".into()));
        }
    }
    let actual_sha: [u8; 20] = whole.finalize().into();
    if !file_digest_matches(entry.size, &entry.sha, &actual_sha) {
        return Err(Error::Format("file digest mismatch".into()));
    }
    loop {
        match source.read(&mut buffer[..1]) {
            Ok(0) => return Ok(()),
            Ok(_) => return Err(Error::Format("extra file data".into())),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Chunk;

    fn entry(bytes: &[u8], split: usize) -> FileEntry {
        let chunks = bytes.chunks(split).enumerate().map(|(i, b)| Chunk {
            sha: Sha1::digest(b).to_vec(),
            offset: (i * split) as u64,
            size: b.len() as u32,
            compressed: 1,
        }).collect();
        FileEntry {
            name: "sample".into(), size: bytes.len() as u64, sha: Sha1::digest(bytes).to_vec(),
            chunks, directory: false, executable: false, link: None,
        }
    }

    #[test]
    fn rejects_holes_overlaps_duplicate_ranges_and_malformed_metadata_before_reading() {
        let valid = entry(b"aaabbb", 3);
        let reject = |bad: FileEntry| {
            let mut source = &b"aaabbb"[..];
            assert!(verify_contents(&bad, &mut source).is_err());
            assert_eq!(source.len(), 6);
        };
        for off in [0, 1, 2, 4, u64::MAX] {
            let mut bad = valid.clone();
            bad.chunks[1].offset = off;
            reject(bad);
        }
        let mut bad = valid.clone();
        bad.chunks.pop();
        reject(bad);
        for len in [0, 4, u32::MAX] {
            let mut bad = valid.clone();
            bad.chunks[1].size = len;
            reject(bad);
        }
        let mut bad = valid.clone();
        bad.sha.pop();
        reject(bad);
        let mut bad = valid.clone();
        bad.chunks[0].sha.clear();
        reject(bad);
        let mut bad = valid.clone();
        bad.link = Some("other".into());
        reject(bad);
        let mut bad = valid;
        bad.directory = true;
        reject(bad);
    }

    #[test]
    fn rejects_incomplete_same_size_stage_and_independent_digest_errors() {
        let valid = entry(b"aaabbb", 3);
        for data in [&b"aaa"[..], b"aaa\0\0\0", b"aaabbbx", b"aaabbx"] {
            assert!(verify_contents(&valid, data).is_err());
        }
        let mut bad = valid.clone();
        bad.sha[0] ^= 1;
        assert!(verify_contents(&bad, &b"aaabbb"[..]).is_err());
        bad = valid;
        bad.chunks[0].sha[0] ^= 1;
        assert!(verify_contents(&bad, &b"aaabbb"[..]).is_err());
    }

    #[test]
    fn permits_repeated_content_at_distinct_offsets_empty_files_and_large_chunks() {
        let large = vec![42u8; 100_000];
        for (bytes, split) in [(&b"aaaaaa"[..], 3), (&b""[..], 1), (large.as_slice(), 70_000)] {
            verify_contents(&entry(bytes, split), bytes).unwrap();
        }
    }

    #[test]
    fn steampipe_empty_digest_requires_exact_eof_and_a_valid_regular_chunkless_layout() {
        let canonical = entry(b"", 1);
        assert_eq!(canonical.sha.as_slice(), EMPTY_SHA1);
        for sha in [ZERO_SHA1, EMPTY_SHA1] {
            let mut valid = canonical.clone();
            valid.sha = sha.to_vec();
            verify_layout(&valid).unwrap();
            verify_contents(&valid, &b""[..]).unwrap();
            assert!(matches!(verify_contents(&valid, &b"x"[..]),
                Err(Error::Format(msg)) if msg == "extra file data"));
            for invalid in [
                FileEntry { directory: true, ..valid.clone() },
                FileEntry { link: Some("other".into()), ..valid.clone() },
                FileEntry { chunks: entry(b"x", 1).chunks, ..valid.clone() },
                FileEntry { chunks: vec![Chunk {
                    sha: EMPTY_SHA1.to_vec(), size: 0, offset: 0, compressed: 0,
                }], ..valid.clone() },
            ] {
                let mut source = &b"x"[..];
                assert!(verify_layout(&invalid).is_err());
                assert!(verify_contents(&invalid, &mut source).is_err());
                assert_eq!(source, b"x", "malformed metadata must fail before reading");
            }
        }
        for sha in [vec![], vec![0; 19], vec![0; 21], vec![0x11; 20]] {
            let invalid = FileEntry { sha, ..canonical.clone() };
            let mut source = &b"x"[..];
            assert!(verify_layout(&invalid).is_err());
            assert!(verify_contents(&invalid, &b""[..]).is_err());
            assert!(verify_contents(&invalid, &mut source).is_err());
            assert_eq!(source, b"x");
        }
        assert!(!file_digest_matches(0, &ZERO_SHA1, &ZERO_SHA1));
        assert!(!file_digest_matches(0, &EMPTY_SHA1, &ZERO_SHA1));
        assert!(!file_digest_matches(0, &[0x11; 20], &EMPTY_SHA1));
    }

    #[test]
    fn steampipe_zero_sentinel_is_never_a_nonempty_digest() {
        let mut nonempty = entry(b"abc", 1);
        nonempty.sha = ZERO_SHA1.to_vec();
        assert!(matches!(verify_contents(&nonempty, &b"abc"[..]),
            Err(Error::Format(msg)) if msg == "file digest mismatch"));
        assert!(!file_digest_matches(3, &ZERO_SHA1, &ZERO_SHA1));
        nonempty.sha = Sha1::digest(b"abc").to_vec();
        verify_contents(&nonempty, &b"abc"[..]).unwrap();
        assert!(verify_contents(&nonempty, &b"ab"[..]).is_err());
        assert!(verify_contents(&nonempty, &b"abcx"[..]).is_err());
    }

    #[test]
    fn a_read_failure_after_the_declared_length_is_not_end_of_file() {
        struct FailingTail;
        impl Read for FailingTail {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("synthetic disconnect"))
            }
        }
        let bytes = &b"abc"[..];
        assert!(matches!(verify_contents(&entry(bytes, 3), bytes.chain(FailingTail)), Err(Error::Io(_))));
        let mut empty = entry(b"", 1);
        empty.sha = ZERO_SHA1.to_vec();
        assert!(matches!(verify_contents(&empty, FailingTail), Err(Error::Io(_))));
        struct InterruptedThenEof(bool);
        impl Read for InterruptedThenEof {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                if !std::mem::replace(&mut self.0, true) {
                    Err(ErrorKind::Interrupted.into())
                } else {
                    Ok(0)
                }
            }
        }
        verify_contents(&empty, InterruptedThenEof(false)).unwrap();
    }
}

//! Offline content checks for a single regular manifest entry.
//! The caller supplies an independently trusted manifest and a stable stream
//! from byte zero. These checks grant no permission to resume, replace or delete.
use super::FileEntry;
use crate::{Error, Result, chunk::MAX_CHUNK_SIZE};
use sha1::{Digest, Sha1};
use std::io::{ErrorKind, Read};

/// Check complete, ordered coverage before any allocation or input.
pub fn verify_layout(entry: &FileEntry) -> Result<()> {
    if entry.directory || entry.link.is_some() || entry.sha.len() != 20 {
        return Err(Error::Format("expected a regular file with a SHA-1 digest".into()));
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
    if whole.finalize().as_slice() != entry.sha.as_slice() {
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
    fn a_read_failure_after_the_declared_length_is_not_end_of_file() {
        struct FailingTail;
        impl Read for FailingTail {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("synthetic disconnect"))
            }
        }
        let bytes = &b"abc"[..];
        assert!(matches!(verify_contents(&entry(bytes, 3), bytes.chain(FailingTail)), Err(Error::Io(_))));
    }
}

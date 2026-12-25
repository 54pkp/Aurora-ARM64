//! Depot manifests: the list of files in one depot version, with the chunks
//! that make up each file. CDN manifests arrive zipped and (usually) with
//! encrypted filenames.

use crate::{Error, Result, crypto};
use prost::Message;
use std::collections::hash_map::RandomState;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::Path;

pub mod audit;

const PAYLOAD: u32 = 0x71F6_17D0;
const METADATA: u32 = 0x1F48_12BE;
const SIGNATURE: u32 = 0x1B81_B817;
const END: u32 = 0x32C4_15AB;

const FLAG_DIRECTORY: u32 = 64;
const FLAG_SYMLINK: u32 = 0x200;
/// EDepotFileFlag::Executable: a Linux or macOS program (needs the x bit).
const FLAG_EXECUTABLE: u32 = 32;
const MAX_MANIFEST_SIZE: usize = 256 * 1024 * 1024;
const MAX_MANIFEST_PREALLOC: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub sha: Vec<u8>,
    pub offset: u64,
    pub size: u32,
    pub compressed: u32,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    /// Relative path with `/` separators.
    pub name: String,
    pub size: u64,
    pub sha: Vec<u8>,
    pub chunks: Vec<Chunk>,
    pub directory: bool,
    /// A program to mark executable (Linux builds).
    pub executable: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub depot: u32,
    pub gid: u64,
    pub encrypted_names: bool,
    pub files: Vec<FileEntry>,
    /// Size on disk when installed.
    pub original_size: u64,
    /// Bytes to download.
    pub compressed_size: u64,
}

impl Manifest {
    /// Parse a manifest exactly as it is stored in `depotcache` (not zipped).
    pub fn parse(data: &[u8]) -> Result<Manifest> {
        if data.len() > MAX_MANIFEST_SIZE {
            return Err(Error::Format("manifest exceeds 256 MiB limit".into()));
        }
        let mut pos = 0;
        let mut m = Manifest::default();
        let mut payload = None;
        let mut saw_metadata = false;
        let mut saw_end = false;
        let u32_at = |p: usize| p.checked_add(4).and_then(|end| data.get(p..end)).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        while let Some(magic) = u32_at(pos) {
            pos += 4;
            if magic == END {
                saw_end = true;
                break;
            }
            let len = u32_at(pos).ok_or_else(|| Error::Format("truncated manifest".into()))? as usize;
            pos += 4;
            let end = pos.checked_add(len).ok_or_else(|| Error::Format("truncated manifest section".into()))?;
            let body = data.get(pos..end).ok_or_else(|| Error::Format("truncated manifest section".into()))?;
            pos = end;
            match magic {
                PAYLOAD => {
                    if payload.is_some() {
                        return Err(Error::Format("duplicate manifest payload section".into()));
                    }
                    payload = Some(proto::ContentManifestPayload::decode(body)?);
                }
                METADATA => {
                    if saw_metadata {
                        return Err(Error::Format("duplicate manifest metadata section".into()));
                    }
                    saw_metadata = true;
                    let meta = proto::ContentManifestMetadata::decode(body)?;
                    m.depot = meta.depot_id();
                    m.gid = meta.gid_manifest();
                    m.encrypted_names = meta.filenames_encrypted();
                    m.original_size = meta.cb_disk_original();
                    m.compressed_size = meta.cb_disk_compressed();
                }
                SIGNATURE => {}
                other => return Err(Error::Format(format!("unknown manifest section {other:#x}"))),
            }
        }
        if !saw_end {
            return Err(Error::Format("truncated manifest: missing end marker".into()));
        }
        if pos != data.len() {
            return Err(Error::Format("trailing data after manifest end marker".into()));
        }
        if !saw_metadata {
            return Err(Error::Format("manifest has no metadata".into()));
        }
        let payload = payload.ok_or_else(|| Error::Format("manifest has no file list".into()))?;
        m.files = payload
            .mappings
            .into_iter()
            .map(|f| -> Result<FileEntry> {
                // Proto2's accessor returns zero for a missing size. Check
                // presence before discarding the wire representation: an
                // omitted field is not evidence of an empty regular file.
                let directory = f.flags() & FLAG_DIRECTORY != 0;
                if !directory && f.linktarget().is_empty() && f.size() == 0
                    && (f.size != Some(0) || !f.chunks.is_empty() || f.flags() & FLAG_SYMLINK != 0)
                {
                    return Err(Error::Format("invalid zero-length regular file mapping".into()));
                }
                let mut chunks: Vec<Chunk> = f
                    .chunks
                    .iter()
                    .map(|c| Chunk { sha: c.sha().to_vec(), offset: c.offset(), size: c.cb_original(), compressed: c.cb_compressed() })
                    .collect();
                chunks.sort_by_key(|c| c.offset);
                Ok(FileEntry {
                    name: f.filename().replace('\\', "/"),
                    size: f.size(),
                    sha: f.sha_content().to_vec(),
                    chunks,
                    directory,
                    executable: f.flags() & FLAG_EXECUTABLE != 0,
                    link: Some(f.linktarget().to_string()).filter(|l| !l.is_empty()),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if m.compressed_size == 0 {
            m.compressed_size = m
                .files
                .iter()
                .flat_map(|f| &f.chunks)
                .try_fold(0u64, |acc, c| acc.checked_add(u64::from(c.compressed)))
                .ok_or_else(|| Error::Format("manifest compressed size overflow".into()))?;
        }
        if m.original_size == 0 {
            m.original_size = m
                .files
                .iter()
                .try_fold(0u64, |acc, f| acc.checked_add(f.size))
                .ok_or_else(|| Error::Format("manifest original size overflow".into()))?;
        }
        Ok(m)
    }

    /// Parse a manifest downloaded from the CDN (a zip with one entry).
    pub fn from_cdn(zipped: &[u8]) -> Result<Manifest> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zipped)).map_err(|e| Error::Format(format!("manifest zip: {e}")))?;
        if archive.len() != 1 {
            return Err(Error::Format("manifest zip must contain exactly one entry".into()));
        }
        let file = archive.by_index(0).map_err(|e| Error::Format(format!("manifest zip: {e}")))?;
        let expected_size = file.size();
        let expected_crc = file.crc32();
        if expected_size > MAX_MANIFEST_SIZE as u64 {
            return Err(Error::Format("manifest exceeds 256 MiB limit".into()));
        }
        let mut raw = Vec::with_capacity((expected_size as usize).min(MAX_MANIFEST_PREALLOC));
        file.take(MAX_MANIFEST_SIZE as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|e| Error::Format(format!("manifest zip: {e}")))?;
        if raw.len() > MAX_MANIFEST_SIZE {
            return Err(Error::Format("manifest exceeds 256 MiB limit".into()));
        }
        if raw.len() as u64 != expected_size {
            return Err(Error::Format(format!(
                "manifest zip size mismatch: got {} bytes, header declares {expected_size}",
                raw.len()
            )));
        }
        if crate::chunk::crc32(&raw) != expected_crc {
            return Err(Error::Format("manifest zip CRC mismatch".into()));
        }
        Manifest::parse(&raw)
    }

    /// Encode in `depotcache` format (plain filenames), so local verification
    /// and the official client can read it.
    pub fn to_bytes(&self) -> Vec<u8> {
        use proto::content_manifest_payload::{FileMapping, file_mapping::ChunkData};
        let payload = proto::ContentManifestPayload {
            mappings: self
                .files
                .iter()
                .map(|f| FileMapping {
                    filename: Some(f.name.replace('/', "\\")),
                    size: Some(f.size),
                    flags: Some(if f.directory { FLAG_DIRECTORY } else { 0 } | if f.executable { FLAG_EXECUTABLE } else { 0 }),
                    sha_content: Some(f.sha.clone()),
                    linktarget: f.link.clone(),
                    chunks: f
                        .chunks
                        .iter()
                        .map(|c| ChunkData { sha: Some(c.sha.clone()), offset: Some(c.offset), cb_original: Some(c.size), cb_compressed: Some(c.compressed), crc: None })
                        .collect(),
                    ..Default::default()
                })
                .collect(),
        };
        let meta = proto::ContentManifestMetadata {
            depot_id: Some(self.depot),
            gid_manifest: Some(self.gid),
            filenames_encrypted: Some(false),
            cb_disk_original: Some(self.original_size),
            cb_disk_compressed: Some(self.compressed_size),
            ..Default::default()
        };
        let mut out = Vec::new();
        for (magic, body) in [(PAYLOAD, payload.encode_to_vec()), (METADATA, meta.encode_to_vec())] {
            out.extend(magic.to_le_bytes());
            out.extend((body.len() as u32).to_le_bytes());
            out.extend(body);
        }
        out.extend(END.to_le_bytes());
        out
    }

    /// Decrypt filenames with the depot key (no-op if they're plain).
    /// Atomic: on any decryption error, filenames and `encrypted_names` remain unchanged.
    pub fn decrypt_names(&mut self, key: &[u8]) -> Result<()> {
        if !self.encrypted_names {
            return Ok(());
        }
        let dk = crypto::DepotKey::new(key)?;
        let mut raw_buf = Vec::with_capacity(256);
        let mut plain_buf = Vec::with_capacity(256);
        let mut decoded: Vec<(String, Option<String>)> = Vec::with_capacity(self.files.len());
        for f in &self.files {
            let name = dk.decrypt_filename_with(&f.name, &mut raw_buf, &mut plain_buf)?.replace('\\', "/");
            let link = match &f.link {
                Some(l) => Some(dk.decrypt_filename_with(l, &mut raw_buf, &mut plain_buf)?),
                None => None,
            };
            decoded.push((name, link));
        }
        for (f, (name, link)) in self.files.iter_mut().zip(decoded) {
            f.name = name;
            f.link = link;
        }
        self.encrypted_names = false;
        Ok(())
    }

    /// Persist this manifest atomically to `path` via a sibling temp file +
    /// `sync_all()` + rename so an interrupted update can never leave a
    /// half-written or corrupted manifest marked as current.
    pub fn write_atomic(&self, path: &Path) -> Result<()> {
        if self.encrypted_names {
            return Err(Error::Format(
                "refusing to persist manifest with encrypted filenames".into(),
            ));
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| Error::Format("manifest path missing parent directory".into()))?;
        crate::install::ensure_real_dir(parent)?;
        fs::create_dir_all(parent)?;
        crate::install::ensure_real_dir(parent)?;
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(Error::Format(format!(
                    "refusing non-regular manifest target: {}",
                    path.display()
                )));
            }
        }
        let encoded = self.to_bytes();
        // Self-check encoded payload before exposing it on disk.
        let parsed = Manifest::parse(&encoded)?;
        if parsed.depot != self.depot || parsed.gid != self.gid {
            return Err(Error::Format("encoded manifest identity mismatch".into()));
        }

        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Format("invalid manifest file name".into()))?;
        let nonce = RandomState::new().build_hasher().finish();
        let tmp = parent.join(format!(".{name}.tmp.{}.{nonce:016x}", std::process::id()));
        let write_res = (|| -> Result<()> {
            let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
            file.write_all(&encoded)?;
            file.sync_all()?;
            drop(file);
            #[cfg(windows)]
            {
                if path.exists() {
                    fs::remove_file(path)?;
                }
            }
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if write_res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write_res
    }

    /// Read and parse a persisted manifest from `path`, verifying it is a
    /// regular non-symlink file within bounds and matches `(expected_depot, expected_gid)`.
    pub fn read_verified(path: &Path, expected_depot: u32, expected_gid: u64) -> Result<Manifest> {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(Error::Format("refusing non-regular cached manifest".into()));
        }
        if meta.len() > MAX_MANIFEST_SIZE as u64 {
            return Err(Error::Format("manifest exceeds 256 MiB limit".into()));
        }
        let mut raw = Vec::with_capacity((meta.len() as usize).min(MAX_MANIFEST_PREALLOC));
        File::open(path)?
            .take(MAX_MANIFEST_SIZE as u64 + 1)
            .read_to_end(&mut raw)?;
        let manifest = Manifest::parse(&raw)?;
        if manifest.depot != expected_depot || manifest.gid != expected_gid {
            return Err(Error::Format(format!(
                "manifest identity mismatch: expected depot {expected_depot} gid {expected_gid}, got depot {} gid {}",
                manifest.depot, manifest.gid
            )));
        }
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our cached copy keeps which files are programs.
    #[test]
    fn keeps_the_executable_flag() {
        let file = |name: &str, executable| FileEntry { name: name.into(), size: 0, sha: vec![0; 20], chunks: vec![], directory: false, executable, link: None };
        let m = Manifest { depot: 1, gid: 2, encrypted_names: false, files: vec![file("Crab Game.x86_64", true), file("UnityPlayer.so", false)], ..Default::default() };
        let back = Manifest::parse(&m.to_bytes()).unwrap();
        let flags: Vec<(&str, bool)> = back.files.iter().map(|f| (f.name.as_str(), f.executable)).collect();
        assert_eq!(flags, vec![("Crab Game.x86_64", true), ("UnityPlayer.so", false)]);
    }

    #[test]
    fn rejects_oversized_cdn_manifest() {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file("m", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
            let block = vec![0u8; 1024 * 1024];
            for _ in 0..257 {
                z.write_all(&block).unwrap();
            }
            z.finish().unwrap();
        }
        let err = Manifest::from_cdn(buf.get_ref()).unwrap_err().to_string();
        assert!(err.contains("256 MiB") || err.contains("limit"), "expected size limit error, got {err}");
    }

    fn section(magic: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn steampipe_empty_regular_files_require_an_explicit_size_before_projection() {
        use proto::content_manifest_payload::{FileMapping, file_mapping::ChunkData};
        let parse = |entry: FileMapping| {
            let payload = proto::ContentManifestPayload { mappings: vec![entry] };
            let mut bytes = section(PAYLOAD, &payload.encode_to_vec());
            bytes.extend(section(METADATA, &proto::ContentManifestMetadata::default().encode_to_vec()));
            bytes.extend(END.to_le_bytes());
            Manifest::parse(&bytes)
        };
        let missing = FileMapping {
            filename: Some("fixture".into()), sha_content: Some(vec![0; 20]), ..Default::default()
        };
        assert!(parse(missing.clone()).is_err());
        let empty = FileMapping { size: Some(0), ..missing.clone() };
        assert_eq!(parse(empty.clone()).unwrap().files[0].size, 0);
        assert!(parse(FileMapping { chunks: vec![ChunkData::default()], ..empty.clone() }).is_err());
        assert!(parse(FileMapping { flags: Some(FLAG_SYMLINK), ..empty }).is_err());
        assert!(parse(FileMapping { flags: Some(FLAG_DIRECTORY), ..missing.clone() }).unwrap().files[0].directory);
        let link = FileMapping { flags: Some(FLAG_SYMLINK), linktarget: Some("target".into()), ..missing };
        assert_eq!(parse(link).unwrap().files[0].link.as_deref(), Some("target"));
    }

    #[test]
    fn rejects_truncated_trailing_duplicate_missing_and_overflowing_manifests() {
        let file = FileEntry { name: "game.bin".into(), size: 12, sha: vec![0xaa; 20], chunks: vec![], directory: false, executable: false, link: None };
        let m = Manifest { depot: 42, gid: 99, encrypted_names: false, files: vec![file], original_size: 12, compressed_size: 8 };
        let valid = m.to_bytes();
        assert_eq!(Manifest::parse(&valid).unwrap().gid, 99);

        // Missing END sentinel (e.g. disk/network truncation right before END) or partial END bytes.
        for cut in 1..=valid.len() {
            assert!(
                Manifest::parse(&valid[..valid.len() - cut]).is_err(),
                "truncation by {cut} bytes must fail"
            );
        }

        // Trailing bytes after END sentinel must fail.
        let mut trailing = valid.clone();
        trailing.extend_from_slice(&[0x00, 0x01]);
        assert!(matches!(Manifest::parse(&trailing), Err(Error::Format(ref s)) if s.contains("trailing")));

        // Missing METADATA section must fail.
        let empty_payload = proto::ContentManifestPayload::default().encode_to_vec();
        let empty_meta = proto::ContentManifestMetadata { depot_id: Some(1), gid_manifest: Some(2), ..Default::default() }.encode_to_vec();
        let mut no_meta = section(PAYLOAD, &empty_payload);
        no_meta.extend_from_slice(&END.to_le_bytes());
        assert!(matches!(Manifest::parse(&no_meta), Err(Error::Format(ref s)) if s.contains("metadata")));

        // Missing PAYLOAD section must fail.
        let mut no_payload = section(METADATA, &empty_meta);
        no_payload.extend_from_slice(&END.to_le_bytes());
        assert!(matches!(Manifest::parse(&no_payload), Err(Error::Format(ref s)) if s.contains("file list")));

        // Duplicate PAYLOAD or METADATA sections must fail.
        let mut dup_payload = section(PAYLOAD, &empty_payload);
        dup_payload.extend_from_slice(&section(PAYLOAD, &empty_payload));
        dup_payload.extend_from_slice(&section(METADATA, &empty_meta));
        dup_payload.extend_from_slice(&END.to_le_bytes());
        assert!(matches!(Manifest::parse(&dup_payload), Err(Error::Format(ref s)) if s.contains("duplicate")));

        let mut dup_meta = section(PAYLOAD, &empty_payload);
        dup_meta.extend_from_slice(&section(METADATA, &empty_meta));
        dup_meta.extend_from_slice(&section(METADATA, &empty_meta));
        dup_meta.extend_from_slice(&END.to_le_bytes());
        assert!(matches!(Manifest::parse(&dup_meta), Err(Error::Format(ref s)) if s.contains("duplicate")));

        // Unknown section magic must fail.
        let mut bad_sec = section(0xDEAD_BEEF, &[]);
        bad_sec.extend_from_slice(&END.to_le_bytes());
        assert!(matches!(Manifest::parse(&bad_sec), Err(Error::Format(_))));

        // Overflowing original_size sum when metadata reports 0 must return Error::Format without panicking.
        let big = FileEntry { name: "a".into(), size: u64::MAX, sha: vec![0; 20], chunks: vec![], directory: false, executable: false, link: None };
        let one = FileEntry { name: "b".into(), size: 1, sha: vec![0; 20], chunks: vec![], directory: false, executable: false, link: None };
        let overflow_m = Manifest { depot: 1, gid: 2, encrypted_names: false, files: vec![big, one], original_size: 0, compressed_size: 0 };
        assert!(matches!(Manifest::parse(&overflow_m.to_bytes()), Err(Error::Format(ref s)) if s.contains("overflow")));
    }

    #[test]
    fn from_cdn_rejects_corrupt_truncated_and_multi_entry_zips_as_format_error() {
        use std::io::Write;
        let m = Manifest {
            depot: 7,
            gid: 11,
            encrypted_names: false,
            files: vec![FileEntry { name: "ok.bin".into(), size: 0, sha: vec![0; 20], chunks: vec![], directory: false, executable: false, link: None }],
            ..Default::default()
        };
        let raw = m.to_bytes();
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file("z", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
            z.write_all(&raw).unwrap();
            z.finish().unwrap();
        }
        let valid_zip = buf.into_inner();
        let parsed = Manifest::from_cdn(&valid_zip).unwrap();
        assert_eq!((parsed.depot, parsed.gid, parsed.files.len()), (7, 11, 1));

        // Corrupt zip CRC in central directory -> must return Error::Format (NOT Error::Io).
        let cd_pos = valid_zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let mut bad_crc = valid_zip.clone();
        bad_crc[cd_pos + 16] ^= 0xff;
        assert!(matches!(Manifest::from_cdn(&bad_crc), Err(Error::Format(_))));

        // Corrupt deflated payload bytes -> must return Error::Format (NOT Error::Io).
        let mut bad_body = valid_zip.clone();
        bad_body[32] ^= 0x55;
        assert!(matches!(Manifest::from_cdn(&bad_body), Err(Error::Format(_))));

        // Truncated zip -> must return Error::Format.
        assert!(matches!(Manifest::from_cdn(&valid_zip[..valid_zip.len() / 2]), Err(Error::Format(_))));

        // Multi-entry zip -> rejected.
        let mut multi = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut multi);
            z.start_file("z", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(&raw).unwrap();
            z.start_file("extra", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"x").unwrap();
            z.finish().unwrap();
        }
        assert!(matches!(Manifest::from_cdn(multi.get_ref()), Err(Error::Format(_))));
    }

    #[test]
    fn decrypt_names_is_atomic_on_corrupt_entry() {
        use base64::Engine;
        let key = [0x44u8; 32];
        let enc_ok = base64::engine::general_purpose::STANDARD.encode(
            crypto::symmetric_encrypt_for_tests(b"dir\\good.bin\0", &key, [1u8; 16]),
        );
        let enc_link = base64::engine::general_purpose::STANDARD.encode(
            crypto::symmetric_encrypt_for_tests(b"target.bin\0", &key, [2u8; 16]),
        );
        let mut m = Manifest {
            depot: 1,
            gid: 2,
            encrypted_names: true,
            files: vec![
                FileEntry { name: enc_ok.clone(), size: 0, sha: vec![], chunks: vec![], directory: false, executable: false, link: Some(enc_link.clone()) },
                FileEntry { name: "!!!corrupt-base64!!!".into(), size: 0, sha: vec![], chunks: vec![], directory: false, executable: false, link: None },
            ],
            ..Default::default()
        };
        assert!(matches!(m.decrypt_names(&key), Err(Error::Crypto(_))));
        // First entry and encrypted_names flag must remain untouched on error.
        assert!(m.encrypted_names);
        assert_eq!(m.files[0].name, enc_ok);
        assert_eq!(m.files[0].link.as_deref(), Some(enc_link.as_str()));

        // Fix second entry and verify clean decryption.
        m.files[1].name = base64::engine::general_purpose::STANDARD.encode(
            crypto::symmetric_encrypt_for_tests(b"dir\\second.bin\0", &key, [3u8; 16]),
        );
        m.decrypt_names(&key).unwrap();
        assert!(!m.encrypted_names);
        assert_eq!(m.files[0].name, "dir/good.bin");
        assert_eq!(m.files[0].link.as_deref(), Some("target.bin"));
        assert_eq!(m.files[1].name, "dir/second.bin");
    }

    #[test]
    fn write_atomic_and_read_verified_reject_encrypted_corrupt_and_mismatched_manifests() {
        let nonce = RandomState::new().build_hasher().finish();
        let root = std::env::temp_dir().join(format!("sir-manifest-atomic-{}-{nonce:x}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("4200_1001.manifest");

        let v1 = Manifest {
            depot: 4200,
            gid: 1001,
            encrypted_names: false,
            files: vec![FileEntry {
                name: "mod/data.bin".into(),
                size: 8,
                sha: vec![0x11; 20],
                chunks: vec![],
                directory: false,
                executable: false,
                link: None,
            }],
            original_size: 8,
            compressed_size: 8,
        };
        v1.write_atomic(&path).unwrap();
        let loaded = Manifest::read_verified(&path, 4200, 1001).unwrap();
        assert_eq!((loaded.depot, loaded.gid, loaded.files.len()), (4200, 1001, 1));

        // Wrong depot or GID must be rejected cleanly as Format/Integrity error.
        let mismatch = Manifest::read_verified(&path, 4200, 1002).unwrap_err();
        assert_eq!(mismatch.classify(), crate::ErrorClass::Integrity);

        // Encrypted-name manifest must be refused before clobbering current manifest.
        let encrypted = Manifest { encrypted_names: true, ..v1.clone() };
        assert!(matches!(encrypted.write_atomic(&path), Err(Error::Format(_))));
        assert_eq!(Manifest::read_verified(&path, 4200, 1001).unwrap().gid, 1001);

        // Atomic replacement with v2 leaves no leftover temp files.
        let v2 = Manifest { gid: 1002, ..v1.clone() };
        v2.write_atomic(&path).unwrap();
        assert_eq!(Manifest::read_verified(&path, 4200, 1002).unwrap().gid, 1002);
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "no temp manifest files may remain");

        // Half-written / truncated manifest on disk must fail read_verified.
        let truncated = &v2.to_bytes()[..v2.to_bytes().len() / 2];
        fs::write(&path, truncated).unwrap();
        let err = Manifest::read_verified(&path, 4200, 1002).unwrap_err();
        assert_eq!(err.classify(), crate::ErrorClass::Integrity);

        let _ = fs::remove_dir_all(&root);
    }
}

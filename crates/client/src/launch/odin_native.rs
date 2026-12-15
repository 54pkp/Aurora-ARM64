//! Native ARM64 launch diagnostics. Unknown evidence preserves the existing path.
//! Do not consult the host's x86 ld.so for a translated guest.
use std::io::{Read, Seek, SeekFrom};

const LOADER: &str = "The ARM64 Linux loader requested by this game is missing. Check the host runtime.";
const X64: &str = "No active x86-64 Linux handler matches this game. Check FEX or another 64-bit translator.";
const X86: &str = "No active i386 Linux handler matches this game. Check FEX or another 32-bit translator.";
const HANDLER: &str = "The registered Linux translator is missing. Check the host runtime.";
const DISABLED: &str = "Linux binary translation is disabled in binfmt_misc. Check the host runtime.";

fn host_loader(mut file: impl Read + Seek, header: &[u8]) -> Option<&'static str> {
    let start = u64::from_le_bytes(header.get(32..40)?.try_into().ok()?);
    let size = u16::from_le_bytes(header.get(54..56)?.try_into().ok()?);
    let count = u16::from_le_bytes(header.get(56..58)?.try_into().ok()?);
    if !(64..=65536).contains(&start) || size != 56 || !(1..=128).contains(&count) {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    for _ in 0..count {
        let mut entry = [0; 56];
        file.read_exact(&mut entry).ok()?;
        if entry[..4] != 3u32.to_le_bytes() {
            continue;
        }
        let offset = u64::from_le_bytes(entry[8..16].try_into().ok()?);
        let len = u64::from_le_bytes(entry[32..40].try_into().ok()?);
        if !(2..=128).contains(&len) || offset > 1024 * 1024 {
            return None;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut data = [0; 128];
        file.read_exact(&mut data[..len as usize]).ok()?;
        // Only fixed system paths. Never probe an arbitrary ELF-provided name.
        return [
            "/lib/ld-linux-aarch64.so.1",
            "/lib64/ld-linux-aarch64.so.1",
            "/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1",
            "/lib/ld-musl-aarch64.so.1",
        ]
        .into_iter()
        .find(|p| p.len() + 1 == len as usize && data[p.len()] == 0 && data[..p.len()] == *p.as_bytes());
    }
    None
}

fn hex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || s.is_empty() || s.len() > 512 || s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[derive(Debug, PartialEq)]
enum Rule<'a> {
    Miss,
    Pinned,
    Path(&'a str),
}

// Only use unambiguous magic registrations. A kernel-held F descriptor
// remains usable after its original path disappears.
fn rule<'a>(text: &'a str, image: &[u8], extension: &str) -> Option<Rule<'a>> {
    match text.lines().next()? {
        "disabled" => return Some(Rule::Miss),
        "enabled" => {}
        _ => return None,
    }
    let field = |prefix: &str| text.lines().find_map(|s| s.strip_prefix(prefix));
    if let Some(ext) = field("extension .") {
        if ext != extension {
            return Some(Rule::Miss);
        }
    } else {
        let magic = hex(field("magic ")?)?;
        let mask = match field("mask ") {
            Some(v) => hex(v)?,
            None => vec![255; magic.len()],
        };
        if mask.len() != magic.len() {
            return None;
        }
        let start = field("offset ")?.parse::<usize>().ok()?;
        let data = image.get(start..start.checked_add(magic.len())?)?;
        if data
            .iter()
            .zip(magic)
            .zip(mask)
            .any(|((&byte, magic), mask)| (byte ^ magic) & mask != 0)
        {
            return Some(Rule::Miss);
        }
    }
    if field("flags:")?.contains('F') {
        return Some(Rule::Pinned);
    }
    Some(Rule::Path(field("interpreter ")?))
}

fn translated(
    image: &[u8],
    reason: &'static str,
    extension: &str,
    status: &str,
    entries: impl Iterator<Item = Option<String>>,
    exists: impl Fn(&str) -> Option<bool>,
) -> Option<&'static str> {
    match status.trim() {
        "disabled" => return Some(DISABLED),
        "enabled" => {}
        _ => return None,
    }
    let mut missing = false;
    for text in entries {
        match rule(&text?, image, extension)? {
            Rule::Miss => {}
            Rule::Pinned => return None,
            Rule::Path(path) => {
                if !path.starts_with('/') || exists(path)? {
                    return None;
                }
                missing = true;
            }
        }
    }
    Some(if missing { HANDLER } else { reason })
}

fn inspect(
    mut file: impl Read + Seek,
    exists: impl Fn(&str) -> Option<bool>,
    translator: impl FnOnce(&[u8], &'static str) -> Option<&'static str>,
) -> Option<&'static str> {
    let mut raw = [0; 256];
    let mut n = 0;
    while n < raw.len() {
        let got = file.read(&mut raw[n..]).ok()?;
        if got == 0 {
            break;
        }
        n += got;
    }
    let h = raw.get(..n)?;
    if h.len() < 52 || !h.starts_with(b"\x7fELF") || h[5..7] != [1, 1] || !matches!(h[16..18], [2 | 3, 0]) {
        return None;
    }
    match (h[4], u16::from_le_bytes([h[18], h[19]])) {
        (2, 183) => (!exists(host_loader(file, h)?)?).then_some(LOADER),
        (2, 62) if n >= 64 => translator(h, X64),
        (1, 3) => translator(h, X86),
        _ => None,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn check(exe: &std::path::Path) -> Result<(), String> {
    use std::{fs, path::Path};
    fn exists(path: &str) -> Option<bool> {
        match fs::metadata(path) {
            Ok(meta) => Some(meta.is_file()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
            _ => None,
        }
    }
    let Ok(file) = fs::File::open(exe) else { return Ok(()) };
    let problem = inspect(file, exists, |image, reason| {
        let base = Path::new("/proc/sys/fs/binfmt_misc");
        let status = fs::read_to_string(base.join("status")).ok()?;
        let entries = fs::read_dir(base).ok()?.filter_map(|result| {
            let Ok(entry) = result else { return Some(None) };
            let name = entry.file_name();
            if name == "register" || name == "status" {
                return None;
            }
            Some(fs::read_to_string(entry.path()).ok())
        });
        let extension = exe.extension().unwrap_or_default().to_str()?;
        translated(image, reason, extension, &status, entries, exists)
    });
    match problem {
        Some(reason) => Err(reason.into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    const X64_RULE: &str = "enabled\ninterpreter /usr/bin/FEX\nflags: OC\noffset 16\nmagic 02003e00\nmask feffffff";
    const X86_RULE: &str = "enabled\ninterpreter /usr/bin/FEX32\nflags: F\noffset 18\nmagic 0300";

    fn game(machine: u16) -> [u8; 256] {
        let mut elf = [0; 256];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        if machine == 3 {
            elf[4] = 1;
        }
        elf[16] = 3;
        elf[18..20].copy_from_slice(&machine.to_le_bytes());
        elf[32] = 64;
        elf[54] = 56;
        elf[56] = 1;
        elf[64] = 3;
        elf[72] = 128;
        let path = b"/lib/ld-linux-aarch64.so.1\0";
        elf[96] = path.len() as u8;
        elf[128..128 + path.len()].copy_from_slice(path);
        elf
    }

    fn run(machine: u16, entries: &[&str], present: Option<bool>) -> Option<&'static str> {
        inspect(
            Cursor::new(game(machine)),
            |_| panic!("guest queried host ld.so"),
            |image, why| {
                translated(image, why, "", "enabled\n", entries.iter().map(|s| Some(s.to_string())), |_| {
                    present
                })
            },
        )
    }

    #[test]
    fn separate_widths_and_masked_pie() {
        assert_eq!(run(62, &[X64_RULE], Some(true)), None);
        assert_eq!(run(3, &[X64_RULE], Some(true)), Some(X86));
        assert_eq!(run(62, &[X86_RULE], Some(true)), Some(X64));
        assert_eq!(run(3, &[X86_RULE], Some(false)), None);
        assert_eq!(run(62, &[], Some(true)), Some(X64));
        assert_eq!(run(3, &["disabled"], Some(true)), Some(X86));
    }

    #[test]
    fn missing_translator_and_retained_kernel_file_are_distinct() {
        assert_eq!(run(62, &[X64_RULE], Some(false)), Some(HANDLER));
        let pinned = X64_RULE.replace(" OC", " OCF");
        assert_eq!(run(62, &[X64_RULE, &pinned], Some(false)), None);
        assert_eq!(run(62, &[X64_RULE], None), None);
        let other = X64_RULE.replace("FEX", "other");
        assert_eq!(run(62, &[&other], Some(true)), None);
    }

    #[test]
    fn disabled_and_unreadable_are_distinct() {
        let status_check = |status| translated(&game(62), X64, "", status, [None].into_iter(), |_| panic!());
        assert_eq!(status_check("disabled"), Some(DISABLED));
        assert_eq!(status_check("enabled"), None);
        assert_eq!(status_check("unknown"), None);
        for entry in ["unexpected", "enabled\nmagic ff", "enabled\noffset 0\nmagic 7f\nmask f"] {
            assert_eq!(run(62, &[entry], Some(true)), None);
        }
        assert_eq!(run(62, &["enabled\nextension .jar\nflags: F"], Some(true)), Some(X64));
    }

    #[test]
    fn only_recognized_dynamic_arm_interpreter_is_probed() {
        let mut elf = game(183);
        let probe = |elf: [u8; 256], present| {
            inspect(
                Cursor::new(elf),
                |path| {
                    assert_eq!(path, "/lib/ld-linux-aarch64.so.1");
                    present
                },
                |_, _| panic!(),
            )
        };
        assert_eq!(probe(elf, Some(false)), Some(LOADER));
        assert_eq!(probe(elf, Some(true)), None);
        assert_eq!(probe(elf, None), None);
        elf[128] = b'x';
        assert_eq!(probe(elf, Some(false)), None);
        elf[64] = 1;
        assert_eq!(probe(elf, Some(false)), None);
    }

    #[test]
    fn unrelated_inputs_do_not_change_route() {
        let mut wrong = game(62);
        wrong[4] = 1;
        for data in [&wrong[..], &game(183)[..89], &game(62)[..15], b"#!/bin/sh", b"MZ", &game(40)[..]] {
            assert_eq!(inspect(Cursor::new(data), |_| panic!(), |_, _| panic!()), None);
        }
    }

    #[test]
    fn retry_after_registration_is_not_cached() {
        let mut starts = 0;
        let mut launch = |entries: &[&str]| -> Result<(), &'static str> {
            if let Some(reason) = run(3, entries, Some(true)) {
                return Err(reason);
            }
            starts += 1;
            Ok(())
        };
        assert_eq!(launch(&[X64_RULE]), Err(X86));
        assert_eq!(launch(&[X86_RULE]), Ok(()));
        assert_eq!(launch(&[]), Err(X86));
        assert_eq!(starts, 1);
    }
}

//! Binary KeyValues, used by PICS package info and `appinfo.vdf`.
//! Numbers are converted to decimal strings so both formats share [`Obj`].

use crate::{Error, Obj, Value};

const OBJECT: u8 = 0x00;
const STRING: u8 = 0x01;
const INT32: u8 = 0x02;
const FLOAT32: u8 = 0x03;
const POINTER: u8 = 0x04;
const COLOR: u8 = 0x06;
const UINT64: u8 = 0x07;
const END: u8 = 0x08;
const INT64: u8 = 0x0A;
const END_ALT: u8 = 0x0B;

pub fn parse(data: &[u8]) -> Result<Obj, Error> {
    let mut r = Reader { data, pos: 0 };
    let root = r.object(0)?;
    // A root may end at EOF, but an explicit terminator cannot hide a suffix.
    if let Some(extra) = r.byte() {
        return Err(Error::Unexpected(char::from(extra), r.pos));
    }
    Ok(root)
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn object(&mut self, depth: usize) -> Result<Obj, Error> {
        if depth >= crate::MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        let mut out = Vec::new();
        loop {
            let Some(kind) = self.byte() else {
                return if depth == 0 { Ok(Obj(out)) } else { Err(Error::Eof) };
            };
            if kind == END || kind == END_ALT {
                return Ok(Obj(out));
            }
            let key = self.cstr()?;
            let value = match kind {
                OBJECT => Value::Obj(self.object(depth + 1)?),
                STRING => Value::Str(self.cstr()?),
                INT32 | POINTER | COLOR => {
                    Value::Str(i32::from_le_bytes(self.take::<4>()?).to_string())
                }
                FLOAT32 => Value::Str(f32::from_le_bytes(self.take::<4>()?).to_string()),
                UINT64 => Value::Str(u64::from_le_bytes(self.take::<8>()?).to_string()),
                INT64 => Value::Str(i64::from_le_bytes(self.take::<8>()?).to_string()),
                other => return Err(Error::Unexpected(other as char, self.pos)),
            };
            out.push((key, value));
        }
    }

    fn byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let end = self.pos.checked_add(N).ok_or(Error::Eof)?;
        let s = self.data.get(self.pos..end).ok_or(Error::Eof)?;
        self.pos = end;
        Ok(s.try_into().unwrap())
    }

    fn cstr(&mut self) -> Result<String, Error> {
        let rest = &self.data[self.pos..];
        let end = rest.iter().position(|&b| b == 0).ok_or(Error::Eof)?;
        self.pos += end + 1;
        Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_nested() {
        let mut d = vec![0x00];
        d.extend(b"123\0");
        d.push(0x02);
        d.extend(b"packageid\0");
        d.extend(123i32.to_le_bytes());
        d.push(0x00);
        d.extend(b"appids\0");
        d.push(0x02);
        d.extend(b"0\0");
        d.extend(440i32.to_le_bytes());
        d.extend([0x08, 0x08, 0x08]);
        let o = super::parse(&d).unwrap();
        let pkg = o.obj("123").unwrap();
        assert_eq!(pkg.u64("packageid"), Some(123));
        assert_eq!(pkg.obj("appids").unwrap().u64("0"), Some(440));
    }

    #[test]
    fn rejects_excessive_depth_and_truncated_nested_eof() {
        let mut deep = Vec::new();
        for _ in 0..65 {
            deep.push(0x00);
            deep.extend_from_slice(b"a\0");
        }
        for _ in 0..66 {
            deep.push(0x08);
        }
        assert!(super::parse(&deep).is_err(), "binary VDF deeper than MAX_DEPTH must fail");

        let truncated = [0x00, b'a', 0x00, 0x01, b'k', 0x00, b'v', 0x00];
        assert!(super::parse(&truncated).is_err(), "truncated nested binary VDF must error on EOF");
    }

    #[test]
    fn keeps_nested_end_markers_empty_fields_and_adjacent_objects() {
        // Both END markers close only the current object. Empty keys and
        // strings are real values, and duplicate sibling names keep order.
        for (end, alternate) in [(0x08, 0x0B), (0x0B, 0x08)] {
            let mut data = b"\x00item\0\x00nested\0\x01\0\0".to_vec();
            data.extend([end, alternate]);
            data.extend_from_slice(b"\x00item\0\x01name\0Second\0");
            data.push(end);
            let implicit = super::parse(&data).unwrap();
            data.push(alternate);
            assert_eq!(super::parse(&data).unwrap(), implicit);
            let mut fields = implicit.iter();
            let (first_key, first) = fields.next().unwrap();
            let (second_key, second) = fields.next().unwrap();
            assert_eq!((first_key, second_key), ("item", "item"));
            assert_eq!(first.get("nested").unwrap().as_obj().unwrap().str(""), Some(""));
            assert_eq!(second.get("name").unwrap().as_str(), Some("Second"));
            assert!(fields.next().is_none());
        }

        for empty in [b"".as_slice(), b"\x08", b"\x0B"] {
            assert!(super::parse(empty).unwrap().iter().next().is_none());
        }
    }

    #[test]
    fn rejects_each_incomplete_field_and_object_boundary() {
        let data = b"\x00item\0\x00nested\0\x01key\0value\0\x07count\0\x08\x0b\0\0\0\0\0\0\x08\x0B";
        for end in 1..data.len() {
            assert!(
                matches!(super::parse(&data[..end]), Err(crate::Error::Eof)),
                "truncation at byte {end} must not load a partial object"
            );
        }
        let parsed = super::parse(data).unwrap();
        let inner = parsed.path(&["item", "nested"]).unwrap();
        assert_eq!(inner.str("key"), Some("value"));
        assert_eq!(inner.u64("count"), Some(0x0b08));
    }

    #[test]
    fn rejects_suffix_after_explicit_root_end_instead_of_loading_prefix() {
        for root_end in [0x08, 0x0B] {
            let mut first = b"\x00item\0\x01name\0First\0\x08".to_vec();
            first.push(root_end);
            let error_pos = first.len() + 1;
            assert!(super::parse(&first).is_ok());
            for tail in [b"\x00later".as_slice(), b"\x00later\0\x08\x08", b"\x08"] {
                let mut bytes = first.clone();
                bytes.extend_from_slice(tail);
                assert!(
                    matches!(super::parse(&bytes), Err(crate::Error::Unexpected(ch, at))
                        if ch == char::from(tail[0]) && at == error_pos),
                    "bytes after the root terminator must not be ignored"
                );
            }
        }
    }
}

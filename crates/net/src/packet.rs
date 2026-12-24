//! Wire format of a protobuf CM message:
//!
//! ```text
//! u32 LE  emsg | 0x8000_0000   (high bit = protobuf message)
//! u32 LE  header length
//! [..]    CMsgProtoBufHeader
//! [..]    body (a protobuf message, type depends on emsg)
//! ```

use crate::{Error, Result, emsg};
use prost::Message;
use proto::CMsgProtoBufHeader;
use std::io::Read;

const PROTO_MASK: u32 = 0x8000_0000;
/// Upper bound for a single decompressed `CMsgMulti` payload (64 MiB).
pub(crate) const MAX_MULTI_UNZIPPED: usize = 64 * 1024 * 1024;
/// Upper bound for eager `Vec::with_capacity` preallocation from untrusted headers.
const MAX_MULTI_PREALLOC: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Packet {
    pub emsg: u32,
    pub header: CMsgProtoBufHeader,
    pub body: Vec<u8>,
}

/// Decoded WebSocket CM frame without allocating a `Vec` for single-packet frames.
#[derive(Debug)]
pub(crate) enum DecodedFrame {
    Empty,
    Single(Packet),
    Multi(Vec<Packet>),
}

impl Packet {
    /// Decode one message. Returns `Ok(None)` for legacy non-protobuf
    /// messages, which the WebSocket transport doesn't use for anything we need.
    pub fn decode(data: &[u8]) -> Result<Option<Packet>> {
        if data.len() < 8 {
            return Err(Error::Truncated);
        }
        let raw = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        if raw & PROTO_MASK == 0 {
            tracing::trace!("skipping non-protobuf message {}", emsg::name(raw));
            return Ok(None);
        }
        let header_len = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let body_start = 8usize.checked_add(header_len).ok_or(Error::Truncated)?;
        if data.len() < body_start {
            return Err(Error::Truncated);
        }
        Ok(Some(Packet {
            emsg: raw & !PROTO_MASK,
            header: CMsgProtoBufHeader::decode(&data[8..body_start])?,
            body: data[body_start..].to_vec(),
        }))
    }

    /// Decode a full WebSocket frame, expanding `CMsgMulti` when needed while
    /// avoiding a `Vec<Packet>` allocation for single-packet frames.
    pub(crate) fn decode_frame(data: &[u8]) -> Result<DecodedFrame> {
        if data.len() > MAX_MULTI_UNZIPPED {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "websocket frame exceeds 64 MiB limit",
            )));
        }
        match Self::decode(data)? {
            Some(p) if p.emsg == emsg::MULTI => Ok(DecodedFrame::Multi(p.unpack_multi()?)),
            Some(p) => Ok(DecodedFrame::Single(p)),
            None => Ok(DecodedFrame::Empty),
        }
    }

    pub fn encode(emsg: u32, header: &CMsgProtoBufHeader, body: &impl Message) -> Vec<u8> {
        let header_len = header.encoded_len();
        let mut out = Vec::with_capacity(8 + header_len + body.encoded_len());
        out.extend_from_slice(&(emsg | PROTO_MASK).to_le_bytes());
        out.extend_from_slice(&(header_len as u32).to_le_bytes());
        header.encode(&mut out).expect("vec grows");
        body.encode(&mut out).expect("vec grows");
        out
    }

    pub fn body<M: Message + Default>(&self) -> Result<M> {
        Ok(M::decode(self.body.as_slice())?)
    }

    pub fn eresult(&self) -> i32 {
        self.header.eresult()
    }

    /// Fail with the header's result code unless it is OK.
    pub fn check(&self) -> Result<&Self> {
        match self.eresult() {
            crate::eresult::OK => Ok(self),
            code => Err(Error::EResult(code, self.header.error_message().to_string())),
        }
    }

    /// Expand a `Multi` message (optionally gzipped) into its inner packets.
    pub fn unpack_multi(&self) -> Result<Vec<Packet>> {
        let multi: proto::CMsgMulti = self.body()?;
        let unzipped = multi.size_unzipped();
        let mut data = multi.message_body.unwrap_or_default();
        if unzipped > 0 {
            if unzipped as usize > MAX_MULTI_UNZIPPED {
                return Err(Error::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "CMsgMulti unzipped payload exceeds 64 MiB limit",
                )));
            }
            let mut out = Vec::with_capacity((unzipped as usize).min(MAX_MULTI_PREALLOC));
            flate2::read::GzDecoder::new(data.as_slice())
                .take(MAX_MULTI_UNZIPPED as u64 + 1)
                .read_to_end(&mut out)?;
            if out.len() > MAX_MULTI_UNZIPPED {
                return Err(Error::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "CMsgMulti gzip stream exceeds 64 MiB limit",
                )));
            }
            if out.len() < unzipped as usize {
                return Err(Error::Truncated);
            }
            if out.len() > unzipped as usize {
                return Err(Error::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "CMsgMulti decompressed payload exceeds declared size_unzipped",
                )));
            }
            data = out;
        } else if data.len() > MAX_MULTI_UNZIPPED {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "CMsgMulti payload exceeds 64 MiB limit",
            )));
        }
        let mut packets = Vec::new();
        let mut rest = data.as_slice();
        while rest.len() >= 4 {
            let len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            let end = 4usize.checked_add(len).ok_or(Error::Truncated)?;
            let chunk = rest.get(4..end).ok_or(Error::Truncated)?;
            if let Some(p) = Packet::decode(chunk)? {
                if p.emsg == emsg::MULTI {
                    return Err(Error::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "nested CMsgMulti is not allowed",
                    )));
                }
                packets.push(p);
            }
            rest = &rest[end..];
        }
        if !rest.is_empty() {
            return Err(Error::Truncated);
        }
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let header = CMsgProtoBufHeader { steamid: Some(42), ..Default::default() };
        let body = proto::CMsgClientHello { protocol_version: Some(65580) };
        let bytes = Packet::encode(emsg::CLIENT_HELLO, &header, &body);
        let p = Packet::decode(&bytes).unwrap().unwrap();
        assert_eq!(p.emsg, emsg::CLIENT_HELLO);
        assert_eq!(p.header.steamid, Some(42));
        let back: proto::CMsgClientHello = p.body().unwrap();
        assert_eq!(back.protocol_version, Some(65580));
    }

    #[test]
    fn multi_with_gzip() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        let inner = Packet::encode(
            emsg::CLIENT_HEARTBEAT,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgClientHeartBeat::default(),
        );
        let mut framed = (inner.len() as u32).to_le_bytes().to_vec();
        framed.extend(&inner);
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&framed).unwrap();
        let multi = proto::CMsgMulti {
            size_unzipped: Some(framed.len() as u32),
            message_body: Some(gz.finish().unwrap()),
        };
        let bytes = Packet::encode(emsg::MULTI, &CMsgProtoBufHeader::default(), &multi);
        let packets = Packet::decode(&bytes).unwrap().unwrap().unpack_multi().unwrap();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].emsg, emsg::CLIENT_HEARTBEAT);
    }

    #[test]
    fn rejects_nested_multi_and_gzip_bomb() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let inner_multi = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti { size_unzipped: Some(0), message_body: Some(Vec::new()) },
        );
        let mut framed = (inner_multi.len() as u32).to_le_bytes().to_vec();
        framed.extend(&inner_multi);
        let outer = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti { size_unzipped: Some(0), message_body: Some(framed) },
        );
        assert!(Packet::decode(&outer).unwrap().unwrap().unpack_multi().is_err(), "nested MULTI must be rejected");

        // 65 MiB gzip bomb (compresses to ~65 KiB of zeros).
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        let block = vec![0u8; 1024 * 1024];
        for _ in 0..65 {
            gz.write_all(&block).unwrap();
        }
        let bomb = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti { size_unzipped: Some(65 * 1024 * 1024), message_body: Some(gz.finish().unwrap()) },
        );
        assert!(Packet::decode(&bomb).unwrap().unwrap().unpack_multi().is_err(), "oversized MULTI gzip must be rejected");
    }

    #[test]
    fn decode_frame_routes_single_empty_and_multi_without_extra_wrapping() {
        // Non-protobuf frame -> Empty.
        let non_proto = [0u8; 8];
        assert!(matches!(Packet::decode_frame(&non_proto).unwrap(), DecodedFrame::Empty));

        // Truncated frame -> Error::Truncated.
        assert!(matches!(Packet::decode_frame(&[1, 2, 3]), Err(Error::Truncated)));

        // Single protobuf packet -> Single (no Vec allocation).
        let header = CMsgProtoBufHeader {
            steamid: Some(77),
            eresult: Some(crate::eresult::OK),
            ..Default::default()
        };
        let body = proto::CMsgClientHello { protocol_version: Some(65580) };
        let bytes = Packet::encode(emsg::CLIENT_HELLO, &header, &body);
        match Packet::decode_frame(&bytes).unwrap() {
            DecodedFrame::Single(p) => {
                assert_eq!(p.emsg, emsg::CLIENT_HELLO);
                assert_eq!(p.header.steamid, Some(77));
                assert!(p.check().is_ok());
                let decoded: proto::CMsgClientHello = p.body().unwrap();
                assert_eq!(decoded.protocol_version, Some(65580));
            }
            other => panic!("expected DecodedFrame::Single, got {other:?}"),
        }

        // Non-OK eresult surfaces Error::EResult from check().
        let err_header = CMsgProtoBufHeader {
            eresult: Some(2),
            error_message: Some("fail".into()),
            ..Default::default()
        };
        let err_bytes = Packet::encode(emsg::CLIENT_HELLO, &err_header, &body);
        let err_pkt = Packet::decode(&err_bytes).unwrap().unwrap();
        assert!(matches!(err_pkt.check(), Err(Error::EResult(2, ref msg)) if msg == "fail"));
    }

    #[test]
    fn multi_rejects_half_packet_trailing_bytes_truncated_inner_and_gzip_size_mismatch() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let inner = Packet::encode(
            emsg::CLIENT_HEARTBEAT,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgClientHeartBeat::default(),
        );
        let mut framed = (inner.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&inner);

        // 1..=3 trailing bytes (truncated length prefix of a second packet) must return Error::Truncated.
        for tail_len in 1..=3usize {
            let mut with_tail = framed.clone();
            with_tail.extend(std::iter::repeat_n(0x11u8, tail_len));
            let multi = Packet::encode(
                emsg::MULTI,
                &CMsgProtoBufHeader::default(),
                &proto::CMsgMulti { size_unzipped: Some(0), message_body: Some(with_tail) },
            );
            let err = Packet::decode_frame(&multi).unwrap_err();
            assert!(matches!(err, Error::Truncated), "tail_len={tail_len} got {err:?}");
            assert_eq!(err.classify(), crate::ErrorClass::TruncatedFrame);
            assert!(err.is_retryable());
        }

        // Truncated inner packet body inside CMsgMulti must return Error::Truncated.
        let mut trunc_inner = framed.clone();
        trunc_inner.extend_from_slice(&(inner.len() as u32).to_le_bytes());
        trunc_inner.extend_from_slice(&inner[..inner.len() / 2]);
        let multi_trunc_inner = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti { size_unzipped: Some(0), message_body: Some(trunc_inner) },
        );
        assert!(matches!(Packet::decode_frame(&multi_trunc_inner), Err(Error::Truncated)));

        // Truncated gzip stream inside CMsgMulti must fail as retryable truncated/IO error.
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&framed).unwrap();
        let compressed = gz.finish().unwrap();
        let multi_trunc_gz = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti {
                size_unzipped: Some(framed.len() as u32),
                message_body: Some(compressed[..compressed.len() - 4].to_vec()),
            },
        );
        let err = Packet::decode_frame(&multi_trunc_gz).unwrap_err();
        assert!(err.is_retryable(), "truncated gzip must classify as retryable, got {:?}", err.diagnostic());

        // Valid gzip whose decompressed length is smaller than declared size_unzipped -> Error::Truncated.
        let multi_short_unzip = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti {
                size_unzipped: Some(framed.len() as u32 + 16),
                message_body: Some(compressed.clone()),
            },
        );
        assert!(matches!(Packet::decode_frame(&multi_short_unzip), Err(Error::Truncated)));

        // Valid gzip whose decompressed length exceeds declared size_unzipped -> protocol error.
        let multi_over_unzip = Packet::encode(
            emsg::MULTI,
            &CMsgProtoBufHeader::default(),
            &proto::CMsgMulti {
                size_unzipped: Some(framed.len() as u32 - 1),
                message_body: Some(compressed),
            },
        );
        let err = Packet::decode_frame(&multi_over_unzip).unwrap_err();
        assert_eq!(err.classify(), crate::ErrorClass::Protocol);
        assert!(!err.is_retryable());
    }
}

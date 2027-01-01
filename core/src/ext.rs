use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use crate::bencode::{self, Value};
use crate::metainfo::{Hash, sha1};
use crate::tracker::{compact_v4, compact_v6, to_compact};

pub const HANDSHAKE: u8 = 0;
pub const UT_METADATA: u8 = 1;
pub const UT_PEX: u8 = 2;
pub const METADATA_PIECE: usize = 16 * 1024;
const MAX_METADATA: usize = 16 << 20;

#[derive(Debug, Clone, Default)]
pub struct ExtHandshake {
    pub metadata: Option<u8>,
    pub pex: Option<u8>,
    pub metadata_size: Option<usize>,
    pub port: Option<u16>,
    pub client: Option<String>,
    pub reqq: Option<usize>,
}

fn small_id(m: &Value, key: &str) -> Option<u8> {
    m.get(key).and_then(Value::int).and_then(|v| u8::try_from(v).ok()).filter(|&v| v != 0)
}

impl ExtHandshake {
    pub fn parse(payload: &[u8]) -> Result<ExtHandshake> {
        let v = bencode::decode(payload)?;
        let m = v.get("m").cloned().unwrap_or(Value::Dict(Default::default()));
        let size = v.get("metadata_size").and_then(Value::int).and_then(|s| usize::try_from(s).ok()).filter(|&s| s > 0 && s <= MAX_METADATA);

        Ok(ExtHandshake {
            metadata: small_id(&m, "ut_metadata"),
            pex: small_id(&m, "ut_pex"),
            metadata_size: size,
            port: v.get("p").and_then(Value::int).and_then(|p| u16::try_from(p).ok()).filter(|&p| p != 0),
            client: v.get("v").and_then(Value::str),
            reqq: v.get("reqq").and_then(Value::int).and_then(|r| usize::try_from(r).ok()),
        })
    }

    pub fn ours(metadata_size: Option<usize>, port: u16) -> Vec<u8> {
        let m = bencode::dict(vec![("ut_metadata", Value::Int(UT_METADATA as i64)), ("ut_pex", Value::Int(UT_PEX as i64))]);
        let mut pairs = vec![("m", m), ("p", Value::Int(port as i64)), ("v", bencode::text("Peerless 0.1.0")), ("reqq", Value::Int(500))];
        if let Some(size) = metadata_size {
            pairs.push(("metadata_size", Value::Int(size as i64)));
        }

        bencode::dict(pairs).encode()
    }
}

#[derive(Debug, PartialEq)]
pub enum MetaMsg {
    Request(u32),
    Data { piece: u32, data: Vec<u8> },
    Reject(u32),
}

pub fn parse_metadata(payload: &[u8]) -> Result<MetaMsg> {
    let (v, used) = bencode::decode_prefix(payload)?;
    let kind = v.get("msg_type").and_then(Value::int).ok_or_else(|| anyhow!("no msg_type"))?;
    let piece = v.get("piece").and_then(Value::int).and_then(|p| u32::try_from(p).ok()).ok_or_else(|| anyhow!("no piece"))?;

    match kind {
        0 => Ok(MetaMsg::Request(piece)),
        1 => Ok(MetaMsg::Data { piece, data: payload[used..].to_vec() }),
        2 => Ok(MetaMsg::Reject(piece)),
        _ => bail!("unknown metadata message"),
    }
}

fn meta_header(kind: i64, piece: u32, total: Option<usize>) -> Vec<u8> {
    let mut pairs = vec![("msg_type", Value::Int(kind)), ("piece", Value::Int(piece as i64))];
    if let Some(t) = total {
        pairs.push(("total_size", Value::Int(t as i64)));
    }

    bencode::dict(pairs).encode()
}

pub fn metadata_request(piece: u32) -> Vec<u8> {
    meta_header(0, piece, None)
}

pub fn metadata_reject(piece: u32) -> Vec<u8> {
    meta_header(2, piece, None)
}

pub fn metadata_data(raw: &[u8], piece: u32) -> Option<Vec<u8>> {
    let start = piece as usize * METADATA_PIECE;
    if start >= raw.len() {
        return None;
    }

    let end = (start + METADATA_PIECE).min(raw.len());
    let mut out = meta_header(1, piece, Some(raw.len()));
    out.extend_from_slice(&raw[start..end]);

    Some(out)
}

pub fn parse_pex(payload: &[u8]) -> Vec<SocketAddr> {
    let v = match bencode::decode(payload) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = v.get("added").and_then(Value::bytes).map(compact_v4).unwrap_or_default();
    out.extend(v.get("added6").and_then(Value::bytes).map(compact_v6).unwrap_or_default());
    out.truncate(200);

    out
}

pub fn pex_message(added: &[SocketAddr], dropped: &[SocketAddr]) -> Vec<u8> {
    let pack = |list: &[SocketAddr], v4: bool| Value::Bytes(list.iter().filter(|a| a.is_ipv4() == v4).flat_map(to_compact).collect());
    let flags = Value::Bytes(vec![0; added.iter().filter(|a| a.is_ipv4()).count()]);

    bencode::dict(vec![
        ("added", pack(added, true)),
        ("added.f", flags),
        ("added6", pack(added, false)),
        ("dropped", pack(dropped, true)),
        ("dropped6", pack(dropped, false)),
    ])
    .encode()
}

pub struct MetaFetch {
    pub size: usize,
    parts: Vec<Option<Vec<u8>>>,
    asked: Vec<Option<Instant>>,
}

impl MetaFetch {
    pub fn new(size: usize) -> MetaFetch {
        let n = size.div_ceil(METADATA_PIECE);

        MetaFetch { size, parts: vec![None; n], asked: vec![None; n] }
    }

    pub fn next_piece(&mut self) -> Option<u32> {
        let now = Instant::now();
        let stale = |t: &Option<Instant>| t.is_none_or(|t| now.duration_since(t) > Duration::from_secs(8));
        let idx = (0..self.parts.len()).find(|&i| self.parts[i].is_none() && stale(&self.asked[i]))?;
        self.asked[idx] = Some(now);

        Some(idx as u32)
    }

    pub fn rejected(&mut self, piece: u32) {
        if let Some(a) = self.asked.get_mut(piece as usize) {
            *a = None;
        }
    }

    pub fn got(&mut self, piece: u32, data: Vec<u8>) {
        let idx = piece as usize;
        let expect = (self.size - idx * METADATA_PIECE).min(METADATA_PIECE);
        if idx < self.parts.len() && data.len() == expect {
            self.parts[idx] = Some(data);
        }
    }

    pub fn has(&self, piece: u32) -> bool {
        self.parts.get(piece as usize).is_some_and(|p| p.is_some())
    }

    pub fn done(&self) -> usize {
        self.parts.iter().filter(|p| p.is_some()).count()
    }

    pub fn total(&self) -> usize {
        self.parts.len()
    }

    pub fn finish(&mut self, hash: &Hash) -> Option<Vec<u8>> {
        if self.done() < self.parts.len() {
            return None;
        }

        let raw: Vec<u8> = self.parts.iter().flatten().flatten().copied().collect();
        if sha1(&raw) == *hash {
            return Some(raw);
        }

        self.parts.iter_mut().for_each(|p| *p = None);
        self.asked.iter_mut().for_each(|a| *a = None);

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_round_trip() {
        let h = ExtHandshake::parse(&ExtHandshake::ours(Some(1234), 6881)).unwrap();
        assert_eq!(h.metadata, Some(UT_METADATA));
        assert_eq!(h.pex, Some(UT_PEX));
        assert_eq!(h.metadata_size, Some(1234));
        assert_eq!(h.port, Some(6881));
    }

    #[test]
    fn metadata_messages() {
        let raw = vec![5u8; METADATA_PIECE + 10];
        let msg = metadata_data(&raw, 1).unwrap();
        assert_eq!(parse_metadata(&msg).unwrap(), MetaMsg::Data { piece: 1, data: vec![5; 10] });
        assert_eq!(parse_metadata(&metadata_request(3)).unwrap(), MetaMsg::Request(3));
        assert!(metadata_data(&raw, 2).is_none());

        let mut f = MetaFetch::new(raw.len());
        assert_eq!(f.next_piece(), Some(0));
        assert_eq!(f.next_piece(), Some(1));
        assert_eq!(f.next_piece(), None);
        f.got(0, raw[..METADATA_PIECE].to_vec());
        f.got(1, vec![5; 10]);
        assert_eq!(f.finish(&sha1(&raw)), Some(raw.clone()));
        f.got(1, vec![5; 10]);
        assert_eq!(f.finish(&[0; 20]), None);
        assert_eq!(f.done(), 0);
    }

    #[test]
    fn pex_round_trip() {
        let peers: Vec<SocketAddr> = vec!["1.2.3.4:5".parse().unwrap(), "[::1]:7".parse().unwrap()];
        assert_eq!(parse_pex(&pex_message(&peers, &[])), peers);
    }
}

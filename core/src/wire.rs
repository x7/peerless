use anyhow::{Result, anyhow, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::metainfo::Hash;

pub const PROTOCOL: &[u8] = b"BitTorrent protocol";
pub const BLOCK: u32 = 16 * 1024;
pub const MAX_MESSAGE: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handshake {
    pub info_hash: Hash,
    pub peer_id: [u8; 20],
    pub extensions: bool,
    pub dht: bool,
}

impl Handshake {
    pub fn to_bytes(&self) -> [u8; 68] {
        let mut out = [0u8; 68];
        out[0] = 19;
        out[1..20].copy_from_slice(PROTOCOL);
        if self.extensions {
            out[25] |= 0x10;
        }

        if self.dht {
            out[27] |= 0x01;
        }

        out[28..48].copy_from_slice(&self.info_hash);
        out[48..68].copy_from_slice(&self.peer_id);

        out
    }

    pub fn parse(buf: &[u8; 68]) -> Result<Handshake> {
        if buf[0] != 19 || &buf[1..20] != PROTOCOL {
            bail!("not a BitTorrent handshake");
        }

        Ok(Handshake {
            info_hash: buf[28..48].try_into()?,
            peer_id: buf[48..68].try_into()?,
            extensions: buf[25] & 0x10 != 0,
            dht: buf[27] & 0x01 != 0,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    KeepAlive,
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    Have(u32),
    Bitfield(Vec<u8>),
    Request { index: u32, begin: u32, length: u32 },
    Piece { index: u32, begin: u32, data: Vec<u8> },
    Cancel { index: u32, begin: u32, length: u32 },
    Port(u16),
    Extended { id: u8, payload: Vec<u8> },
    Unknown(u8),
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    let s = b.get(at..at + 4).ok_or_else(|| anyhow!("message too short"))?;

    Ok(u32::from_be_bytes(s.try_into()?))
}

fn triple(b: &[u8]) -> Result<(u32, u32, u32)> {
    if b.len() != 12 {
        bail!("bad request length");
    }

    Ok((u32_at(b, 0)?, u32_at(b, 4)?, u32_at(b, 8)?))
}

impl Message {
    pub fn parse(body: &[u8]) -> Result<Message> {
        let (id, rest) = match body.split_first() {
            Some((&id, rest)) => (id, rest),
            None => return Ok(Message::KeepAlive),
        };

        let msg = match id {
            0 => Message::Choke,
            1 => Message::Unchoke,
            2 => Message::Interested,
            3 => Message::NotInterested,
            4 => Message::Have(u32_at(rest, 0)?),
            5 => Message::Bitfield(rest.to_vec()),
            6 => {
                let (index, begin, length) = triple(rest)?;
                Message::Request { index, begin, length }
            }
            7 => Message::Piece { index: u32_at(rest, 0)?, begin: u32_at(rest, 4)?, data: rest[8..].to_vec() },
            8 => {
                let (index, begin, length) = triple(rest)?;
                Message::Cancel { index, begin, length }
            }
            9 => Message::Port(u16::from_be_bytes(rest.get(..2).ok_or_else(|| anyhow!("short port"))?.try_into()?)),
            20 => Message::Extended { id: *rest.first().ok_or_else(|| anyhow!("short extended"))?, payload: rest[1..].to_vec() },
            other => Message::Unknown(other),
        };

        Ok(msg)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::new();
        let push_triple = |body: &mut Vec<u8>, id: u8, a: u32, b: u32, c: u32| {
            body.push(id);
            body.extend_from_slice(&a.to_be_bytes());
            body.extend_from_slice(&b.to_be_bytes());
            body.extend_from_slice(&c.to_be_bytes());
        };
        match self {
            Message::KeepAlive => {}
            Message::Choke => body.push(0),
            Message::Unchoke => body.push(1),
            Message::Interested => body.push(2),
            Message::NotInterested => body.push(3),
            Message::Have(i) => {
                body.push(4);
                body.extend_from_slice(&i.to_be_bytes());
            }
            Message::Bitfield(bits) => {
                body.push(5);
                body.extend_from_slice(bits);
            }
            Message::Request { index, begin, length } => push_triple(&mut body, 6, *index, *begin, *length),
            Message::Piece { index, begin, data } => {
                body.push(7);
                body.extend_from_slice(&index.to_be_bytes());
                body.extend_from_slice(&begin.to_be_bytes());
                body.extend_from_slice(data);
            }
            Message::Cancel { index, begin, length } => push_triple(&mut body, 8, *index, *begin, *length),
            Message::Port(p) => {
                body.push(9);
                body.extend_from_slice(&p.to_be_bytes());
            }
            Message::Extended { id, payload } => {
                body.push(20);
                body.push(*id);
                body.extend_from_slice(payload);
            }
            Message::Unknown(id) => body.push(*id),
        }

        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&body);

        out
    }
}

pub async fn read_message<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Message> {
    let len = r.read_u32().await? as usize;
    if len > MAX_MESSAGE {
        bail!("message of {len} bytes is too large");
    }

    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;

    Message::parse(&body)
}

pub async fn write_message<W: AsyncWriteExt + Unpin>(w: &mut W, msg: &Message) -> Result<()> {
    w.write_all(&msg.to_bytes()).await?;

    Ok(())
}

pub fn client_name(peer_id: &[u8; 20]) -> String {
    let known: &[(&[u8], &str)] = &[
        (b"qB", "qBittorrent"),
        (b"TR", "Transmission"),
        (b"UT", "\u{b5}Torrent"),
        (b"LT", "libtorrent"),
        (b"lt", "libTorrent"),
        (b"DE", "Deluge"),
        (b"AZ", "Vuze"),
        (b"BI", "BiglyBT"),
        (b"PL", "Peerless"),
        (b"A2", "aria2"),
        (b"BT", "BitTorrent"),
        (b"WW", "WebTorrent"),
        (b"FD", "Free Download Manager"),
        (b"TX", "Tixati"),
        (b"RQ", "rqbit"),
    ];
    let azureus = peer_id[0] == b'-' && peer_id[7] == b'-';
    if !azureus {
        return String::from_utf8_lossy(&peer_id[..8]).chars().filter(|c| c.is_ascii_graphic()).collect::<String>();
    }

    let code = &peer_id[1..3];
    let ver: String = peer_id[3..7].iter().map(|&c| c as char).filter(char::is_ascii_alphanumeric).collect();
    let name = known.iter().find(|(c, _)| *c == code).map(|(_, n)| n.to_string());

    match name {
        Some(n) => format!("{n} {}", ver.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(".")),
        None => String::from_utf8_lossy(&peer_id[1..7]).into_owned(),
    }
}

pub fn make_peer_id() -> [u8; 20] {
    let mut id = *b"-PL0100-000000000000";
    for b in &mut id[8..] {
        *b = b"0123456789abcdefghijklmnopqrstuvwxyz"[rand::random_range(0..36)];
    }

    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_round_trip() {
        let h = Handshake { info_hash: [7; 20], peer_id: make_peer_id(), extensions: true, dht: true };
        assert_eq!(Handshake::parse(&h.to_bytes()).unwrap(), h);
    }

    #[test]
    fn messages_round_trip() {
        let all = vec![
            Message::Choke,
            Message::Have(9),
            Message::Bitfield(vec![0xff, 0x80]),
            Message::Request { index: 1, begin: 16384, length: 16384 },
            Message::Piece { index: 2, begin: 0, data: vec![1, 2, 3] },
            Message::Cancel { index: 1, begin: 0, length: 5 },
            Message::Port(6881),
            Message::Extended { id: 0, payload: b"de".to_vec() },
        ];
        for m in all {
            let bytes = m.to_bytes();
            assert_eq!(Message::parse(&bytes[4..]).unwrap(), m);
        }

        assert_eq!(Message::parse(&[]).unwrap(), Message::KeepAlive);
        assert!(Message::parse(&[6, 0, 0]).is_err());
    }

    #[test]
    fn names_clients() {
        assert_eq!(client_name(b"-qB4650-abcdefghijkl"), "qBittorrent 4.6.5.0");
        assert!(client_name(&make_peer_id()).starts_with("Peerless"));
    }
}

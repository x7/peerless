use anyhow::{Result, anyhow, bail};
use url::Url;

use crate::metainfo::{Hash, hex, parse_hex};

#[derive(Debug, Clone, PartialEq)]
pub struct Magnet {
    pub info_hash: Hash,
    pub name: Option<String>,
    pub trackers: Vec<String>,
    pub peers: Vec<String>,
}

fn base32(s: &str) -> Option<Hash> {
    if s.len() != 32 {
        return None;
    }

    let mut bits = 0u64;
    let mut count = 0;
    let mut out = Vec::with_capacity(20);
    for c in s.bytes() {
        let v = match c.to_ascii_uppercase() {
            b'A'..=b'Z' => c.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | v as u64;
        count += 5;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }

    out.try_into().ok()
}

fn btih(xt: &str) -> Option<Hash> {
    let rest = xt.strip_prefix("urn:btih:")?;

    parse_hex(rest).or_else(|| base32(rest))
}

impl Magnet {
    pub fn parse(s: &str) -> Result<Magnet> {
        let url = Url::parse(s.trim())?;
        if url.scheme() != "magnet" {
            bail!("not a magnet link");
        }

        let mut hash = None;
        let mut name = None;
        let mut trackers = Vec::new();
        let mut peers = Vec::new();
        for (k, v) in url.query_pairs() {
            match k.as_ref() {
                "xt" => hash = hash.or_else(|| btih(&v)),
                "dn" => name = Some(v.into_owned()),
                "tr" => trackers.push(v.into_owned()),
                "x.pe" => peers.push(v.into_owned()),
                _ => {}
            }
        }

        let info_hash = hash.ok_or_else(|| anyhow!("magnet link has no BitTorrent info hash"))?;

        Ok(Magnet { info_hash, name, trackers, peers })
    }

    pub fn to_uri(&self) -> String {
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let mut out = format!("magnet:?xt=urn:btih:{}", hex(&self.info_hash));
        if let Some(n) = &self.name {
            out += &format!("&dn={}", enc(n));
        }

        for t in &self.trackers {
            out += &format!("&tr={}", enc(t));
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_magnet() {
        let m = Magnet::parse("magnet:?xt=urn:btih:a9993e364706816aba3e25717850c26c9cd0d89d&dn=My%20File&tr=udp%3A%2F%2Ft.example%3A80&tr=http://x/a").unwrap();
        assert_eq!(hex(&m.info_hash), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(m.name.as_deref(), Some("My File"));
        assert_eq!(m.trackers, vec!["udp://t.example:80".to_string(), "http://x/a".to_string()]);
        assert_eq!(Magnet::parse(&m.to_uri()).unwrap(), m);
    }

    #[test]
    fn parses_base32_magnet() {
        let m = Magnet::parse("magnet:?xt=urn:btih:VGMT4NSHA2AWVOR6EVYXQUGCNSONBWE5").unwrap();
        assert_eq!(hex(&m.info_hash), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn rejects_other_links() {
        assert!(Magnet::parse("https://example.com").is_err());
        assert!(Magnet::parse("magnet:?dn=nothing").is_err());
    }
}

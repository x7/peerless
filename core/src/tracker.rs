use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use percent_encoding::{NON_ALPHANUMERIC, percent_encode};
use tokio::net::{UdpSocket, lookup_host};
use tokio::time::timeout;

use crate::bencode::{self, Value};
use crate::metainfo::Hash;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    None,
    Started,
    Stopped,
    Completed,
}

#[derive(Debug, Clone)]
pub struct Announce {
    pub info_hash: Hash,
    pub peer_id: [u8; 20],
    pub port: u16,
    pub uploaded: u64,
    pub downloaded: u64,
    pub left: u64,
    pub event: Event,
}

#[derive(Debug, Clone, Default)]
pub struct Response {
    pub interval: u64,
    pub peers: Vec<SocketAddr>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
}

pub fn compact_v4(b: &[u8]) -> Vec<SocketAddr> {
    b.chunks_exact(6).map(|c| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(c[0], c[1], c[2], c[3])), u16::from_be_bytes([c[4], c[5]]))).filter(|a| a.port() != 0).collect()
}

pub fn compact_v6(b: &[u8]) -> Vec<SocketAddr> {
    let addr = |c: &[u8]| {
        let ip: [u8; 16] = c[..16].try_into().unwrap();

        SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), u16::from_be_bytes([c[16], c[17]]))
    };

    b.chunks_exact(18).map(addr).filter(|a| a.port() != 0).collect()
}

pub fn to_compact(a: &SocketAddr) -> Vec<u8> {
    let mut out = match a.ip() {
        IpAddr::V4(ip) => ip.octets().to_vec(),
        IpAddr::V6(ip) => ip.octets().to_vec(),
    };
    out.extend_from_slice(&a.port().to_be_bytes());

    out
}

fn event_name(e: Event) -> Option<&'static str> {
    match e {
        Event::None => None,
        Event::Started => Some("started"),
        Event::Stopped => Some("stopped"),
        Event::Completed => Some("completed"),
    }
}

fn http_url(base: &str, a: &Announce) -> String {
    let sep = match base.contains('?') {
        true => '&',
        false => '?',
    };
    let mut url = format!(
        "{base}{sep}info_hash={}&peer_id={}&port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant=80",
        percent_encode(&a.info_hash, NON_ALPHANUMERIC),
        percent_encode(&a.peer_id, NON_ALPHANUMERIC),
        a.port,
        a.uploaded,
        a.downloaded,
        a.left
    );
    if let Some(e) = event_name(a.event) {
        url += &format!("&event={e}");
    }

    url
}

fn dict_peers(list: &[Value]) -> Vec<SocketAddr> {
    let one = |p: &Value| {
        let ip: IpAddr = p.get("ip")?.str()?.parse().ok()?;
        let port = u16::try_from(p.get("port")?.int()?).ok()?;

        Some(SocketAddr::new(ip, port))
    };

    list.iter().filter_map(one).collect()
}

pub fn parse_http(body: &[u8]) -> Result<Response> {
    let v = bencode::decode(body).map_err(|e| anyhow!("tracker sent a bad reply: {e}"))?;
    if let Some(reason) = v.get("failure reason").and_then(Value::str) {
        bail!("Tracker says: {reason}");
    }

    let mut peers = match v.get("peers") {
        Some(Value::Bytes(b)) => compact_v4(b),
        Some(Value::List(l)) => dict_peers(l),
        _ => Vec::new(),
    };
    peers.extend(v.get("peers6").and_then(Value::bytes).map(compact_v6).unwrap_or_default());
    let count = |k: &str| v.get(k).and_then(Value::int).and_then(|n| u32::try_from(n).ok());

    Ok(Response {
        interval: v.get("interval").and_then(Value::int).unwrap_or(1800).clamp(60, 3600) as u64,
        peers,
        seeders: count("complete"),
        leechers: count("incomplete"),
    })
}

fn http_error(e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        return anyhow!("Timed out");
    }

    if e.is_connect() {
        return anyhow!("Could not connect");
    }

    anyhow!("{}", e.without_url())
}

async fn announce_http(client: &reqwest::Client, url: &str, a: &Announce) -> Result<Response> {
    let resp = client.get(http_url(url, a)).timeout(Duration::from_secs(20)).send().await.map_err(http_error)?;
    if !resp.status().is_success() {
        bail!("Tracker replied with HTTP {}", resp.status().as_u16());
    }

    let body = resp.bytes().await.map_err(http_error)?;

    parse_http(&body)
}

const UDP_MAGIC: u64 = 0x41727101980;

fn udp_event(e: Event) -> u32 {
    match e {
        Event::None => 0,
        Event::Completed => 1,
        Event::Started => 2,
        Event::Stopped => 3,
    }
}

async fn udp_round(sock: &UdpSocket, packet: &[u8], tid: u32, wait: Duration) -> Result<Vec<u8>> {
    sock.send(packet).await?;
    let mut buf = vec![0u8; 4096];
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let n = tokio::time::timeout_at(deadline, sock.recv(&mut buf)).await??;
        let reply = &buf[..n];
        let matches = n >= 8 && u32::from_be_bytes(reply[4..8].try_into()?) == tid;
        if !matches {
            continue;
        }

        if u32::from_be_bytes(reply[..4].try_into()?) == 3 {
            bail!("Tracker says: {}", String::from_utf8_lossy(&reply[8..]));
        }

        return Ok(reply.to_vec());
    }
}

async fn udp_try(sock: &UdpSocket, packet_for: impl Fn(u32) -> Vec<u8>, tries: u32) -> Result<Vec<u8>> {
    let mut last = anyhow!("no reply");
    for n in 0..tries {
        let tid: u32 = rand::random();
        match udp_round(sock, &packet_for(tid), tid, Duration::from_secs(4 << n)).await {
            Ok(r) => return Ok(r),
            Err(e) => last = e,
        }
    }

    Err(last)
}

async fn announce_udp(url: &url::Url, a: &Announce) -> Result<Response> {
    let host = url.host_str().ok_or_else(|| anyhow!("tracker URL has no host"))?;
    let port = url.port().ok_or_else(|| anyhow!("tracker URL has no port"))?;
    let addr = lookup_host((host, port)).await?.next().ok_or_else(|| anyhow!("could not resolve {host}"))?;
    let bind: SocketAddr = match addr.is_ipv4() {
        true => "0.0.0.0:0".parse()?,
        false => "[::]:0".parse()?,
    };
    let sock = UdpSocket::bind(bind).await?;
    sock.connect(addr).await?;

    let connect = |tid: u32| [UDP_MAGIC.to_be_bytes().as_slice(), &0u32.to_be_bytes(), &tid.to_be_bytes()].concat();
    let reply = udp_try(&sock, connect, 2).await?;
    if reply.len() < 16 {
        bail!("short connect reply");
    }

    let conn = reply[8..16].to_vec();
    let key: u32 = rand::random();
    let packet = |tid: u32| {
        let mut p = conn.clone();
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend_from_slice(&tid.to_be_bytes());
        p.extend_from_slice(&a.info_hash);
        p.extend_from_slice(&a.peer_id);
        p.extend_from_slice(&a.downloaded.to_be_bytes());
        p.extend_from_slice(&a.left.to_be_bytes());
        p.extend_from_slice(&a.uploaded.to_be_bytes());
        p.extend_from_slice(&udp_event(a.event).to_be_bytes());
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(&key.to_be_bytes());
        p.extend_from_slice(&(-1i32).to_be_bytes());
        p.extend_from_slice(&a.port.to_be_bytes());

        p
    };
    let reply = udp_try(&sock, packet, 2).await?;
    if reply.len() < 20 {
        bail!("short announce reply");
    }

    let num = |at: usize| u32::from_be_bytes(reply[at..at + 4].try_into().unwrap());
    let peers = match addr.is_ipv4() {
        true => compact_v4(&reply[20..]),
        false => compact_v6(&reply[20..]),
    };

    Ok(Response { interval: (num(8) as u64).clamp(60, 3600), peers, leechers: Some(num(12)), seeders: Some(num(16)) })
}

pub async fn announce(client: &reqwest::Client, url: &str, a: &Announce) -> Result<Response> {
    let parsed = url::Url::parse(url)?;
    let work = async {
        match parsed.scheme() {
            "http" | "https" => announce_http(client, url, a).await,
            "udp" => announce_udp(&parsed, a).await,
            other => bail!("unsupported tracker type {other}"),
        }
    };

    timeout(Duration::from_secs(30), work).await.map_err(|_| anyhow!("Timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compact_and_dict_replies() {
        let compact = bencode::dict(vec![("interval", Value::Int(900)), ("complete", Value::Int(3)), ("peers", Value::Bytes(vec![127, 0, 0, 1, 0x1a, 0xe1]))]).encode();
        let r = parse_http(&compact).unwrap();
        assert_eq!(r.peers, vec!["127.0.0.1:6881".parse().unwrap()]);
        assert_eq!(r.interval, 900);
        assert_eq!(r.seeders, Some(3));

        let list = Value::List(vec![bencode::dict(vec![("ip", bencode::text("10.0.0.2")), ("port", Value::Int(51413))])]);
        let r = parse_http(&bencode::dict(vec![("peers", list)]).encode()).unwrap();
        assert_eq!(r.peers, vec!["10.0.0.2:51413".parse().unwrap()]);

        let fail = bencode::dict(vec![("failure reason", bencode::text("unregistered torrent"))]).encode();
        assert!(parse_http(&fail).unwrap_err().to_string().contains("unregistered"));
    }

    #[test]
    fn encodes_announce_url() {
        let a = Announce { info_hash: [0xab; 20], peer_id: *b"-PL0100-abcdefghijkl", port: 6881, uploaded: 1, downloaded: 2, left: 3, event: Event::Started };
        let url = http_url("http://t.example/announce?key=x", &a);
        assert!(url.starts_with("http://t.example/announce?key=x&info_hash=%AB%AB"));
        assert!(url.ends_with("&event=started"));
    }

    #[test]
    fn compact_round_trip() {
        let a: SocketAddr = "[2001:db8::1]:6881".parse().unwrap();
        assert_eq!(compact_v6(&to_compact(&a)), vec![a]);
        let b: SocketAddr = "1.2.3.4:80".parse().unwrap();
        assert_eq!(compact_v4(&to_compact(&b)), vec![b]);
    }
}

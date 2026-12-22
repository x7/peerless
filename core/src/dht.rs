use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use tokio::net::{UdpSocket, lookup_host};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::bencode::{self, Value};
use crate::metainfo::{Hash, sha1};
use crate::tracker::{compact_v4, to_compact};

const K: usize = 8;
const ALPHA: usize = 6;
const ROUTERS: &[&str] = &["router.bittorrent.com:6881", "dht.transmissionbt.com:6881", "router.utorrent.com:6881", "dht.libtorrent.org:25401"];

#[derive(Debug, Clone)]
struct Node {
    id: Hash,
    addr: SocketAddr,
    seen: Instant,
    fails: u8,
}

fn distance(a: &Hash, b: &Hash) -> Hash {
    let mut out = [0u8; 20];
    for i in 0..20 {
        out[i] = a[i] ^ b[i];
    }

    out
}

fn bucket_of(own: &Hash, id: &Hash) -> usize {
    let d = distance(own, id);
    let zeros = d.iter().position(|&b| b != 0).map(|i| i * 8 + d[i].leading_zeros() as usize).unwrap_or(159);

    zeros.min(159)
}

struct Table {
    own: Hash,
    buckets: Vec<Vec<Node>>,
}

impl Table {
    fn insert(&mut self, id: Hash, addr: SocketAddr) {
        if id == self.own || !usable(&addr) {
            return;
        }

        let b = &mut self.buckets[bucket_of(&self.own, &id)];
        if let Some(n) = b.iter_mut().find(|n| n.id == id) {
            n.addr = addr;
            n.seen = Instant::now();
            n.fails = 0;

            return;
        }

        if b.len() < K {
            b.push(Node { id, addr, seen: Instant::now(), fails: 0 });
            return;
        }

        if let Some(bad) = b.iter_mut().find(|n| n.fails >= 2 || n.seen.elapsed() > Duration::from_secs(900)) {
            *bad = Node { id, addr, seen: Instant::now(), fails: 0 };
        }
    }

    fn failed(&mut self, addr: &SocketAddr) {
        for b in &mut self.buckets {
            b.iter_mut().filter(|n| n.addr == *addr).for_each(|n| n.fails += 1);
            b.retain(|n| n.fails < 4);
        }
    }

    fn closest(&self, target: &Hash, n: usize) -> Vec<Node> {
        let mut all: Vec<Node> = self.buckets.iter().flatten().filter(|n| n.fails < 2).cloned().collect();
        all.sort_by_key(|node| distance(&node.id, target));
        all.truncate(n);

        all
    }

    fn len(&self) -> usize {
        self.buckets.iter().map(Vec::len).sum()
    }
}

fn usable(addr: &SocketAddr) -> bool {
    addr.port() != 0 && !addr.ip().is_unspecified() && addr.is_ipv4()
}

fn compact_nodes(nodes: &[Node]) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nodes {
        out.extend_from_slice(&n.id);
        out.extend_from_slice(&to_compact(&n.addr));
    }

    out
}

fn parse_nodes(b: &[u8]) -> Vec<(Hash, SocketAddr)> {
    let one = |c: &[u8]| {
        let id: Hash = c[..20].try_into().ok()?;
        let addr = compact_v4(&c[20..26]).pop()?;

        Some((id, addr))
    };

    b.chunks_exact(26).filter_map(one).collect()
}

struct Stored {
    addr: SocketAddr,
    at: Instant,
}

pub struct Dht {
    sock: UdpSocket,
    id: Hash,
    table: Mutex<Table>,
    pending: Mutex<HashMap<u16, oneshot::Sender<Value>>>,
    store: Mutex<HashMap<Hash, Vec<Stored>>>,
    secret: [u8; 16],
    tid: AtomicU16,
}

struct Lookup {
    target: Hash,
    query: &'static str,
    cands: Vec<(Hash, SocketAddr)>,
    asked: HashSet<SocketAddr>,
    answered: Vec<(Hash, SocketAddr, Option<Vec<u8>>)>,
    peers: HashSet<SocketAddr>,
}

impl Lookup {
    fn add(&mut self, id: Hash, addr: SocketAddr) {
        if !usable(&addr) || self.cands.iter().any(|(_, a)| *a == addr) {
            return;
        }

        self.cands.push((id, addr));
        let target = self.target;
        self.cands.sort_by_key(|(id, _)| distance(id, &target));
    }

    fn new(target: Hash, query: &'static str) -> Lookup {
        Lookup { target, query, cands: Vec::new(), asked: HashSet::new(), answered: Vec::new(), peers: HashSet::new() }
    }

    fn next(&mut self) -> Option<(Hash, SocketAddr)> {
        let found = self.cands.iter().take(K * 2).find(|(_, a)| !self.asked.contains(a)).copied()?;
        self.asked.insert(found.1);

        Some(found)
    }

    fn take(&mut self, id: Hash, addr: SocketAddr, r: &Value) -> Vec<SocketAddr> {
        let nodes = r.get("nodes").and_then(Value::bytes).map(parse_nodes).unwrap_or_default();
        for (nid, naddr) in nodes {
            self.add(nid, naddr);
        }

        let values = r.get("values").and_then(Value::list).unwrap_or(&[]);
        let fresh: Vec<SocketAddr> = values.iter().filter_map(Value::bytes).flat_map(compact_v4).filter(|a| !self.peers.contains(a)).collect();
        self.peers.extend(fresh.iter().copied());
        let token = r.get("token").and_then(Value::bytes).map(<[u8]>::to_vec);
        self.answered.push((id, addr, token));

        fresh
    }
}

impl Dht {
    pub async fn start(port: u16, id: Option<Hash>) -> Result<Arc<Dht>> {
        let sock = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)).await?;
        let id = id.unwrap_or_else(rand::random);
        let dht = Arc::new(Dht {
            sock,
            id,
            table: Mutex::new(Table { own: id, buckets: vec![Vec::new(); 160] }),
            pending: Mutex::new(HashMap::new()),
            store: Mutex::new(HashMap::new()),
            secret: rand::random(),
            tid: AtomicU16::new(rand::random()),
        });
        let recv = dht.clone();
        tokio::spawn(async move { recv.recv_loop().await });

        Ok(dht)
    }

    pub fn id(&self) -> Hash {
        self.id
    }

    pub fn port(&self) -> u16 {
        self.sock.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    pub fn node_count(&self) -> usize {
        self.table.lock().unwrap().len()
    }

    pub fn nodes(&self) -> Vec<SocketAddr> {
        self.table.lock().unwrap().buckets.iter().flatten().map(|n| n.addr).collect()
    }

    pub fn add_node(self: &Arc<Self>, addr: SocketAddr) {
        let me = self.clone();
        tokio::spawn(async move {
            let _ = me.query(addr, "ping", vec![]).await;
        });
    }

    async fn recv_loop(self: Arc<Self>) {
        let mut buf = vec![0u8; 2048];
        loop {
            let (n, from) = match self.sock.recv_from(&mut buf).await {
                Ok(r) => r,
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            if let Ok(v) = bencode::decode(&buf[..n]) {
                self.handle(v, from).await;
            }
        }
    }

    async fn handle(&self, v: Value, from: SocketAddr) {
        let kind = v.get("y").and_then(Value::bytes).unwrap_or(b"");
        let tid = v.get("t").and_then(Value::bytes).map(<[u8]>::to_vec).unwrap_or_default();
        if kind == b"q" {
            self.answer(&v, &tid, from).await;
            return;
        }

        let key = match <[u8; 2]>::try_from(tid.as_slice()) {
            Ok(k) => u16::from_be_bytes(k),
            Err(_) => return,
        };
        let waiter = self.pending.lock().unwrap().remove(&key);
        if let (Some(tx), Some(r)) = (waiter, v.get("r")) {
            let _ = tx.send(r.clone());
        }
    }

    fn token(&self, ip: &IpAddr) -> Vec<u8> {
        let mut buf = self.secret.to_vec();
        buf.extend_from_slice(ip.to_string().as_bytes());

        sha1(&buf)[..8].to_vec()
    }

    fn reply(&self, q: &[u8], a: &Value, from: SocketAddr) -> Result<Vec<(&'static str, Value)>> {
        let id = |k: &str| a.get(k).and_then(Value::bytes).and_then(|b| <Hash>::try_from(b).ok());
        let me = Value::Bytes(self.id.to_vec());
        let closest = |t: &Hash| Value::Bytes(compact_nodes(&self.table.lock().unwrap().closest(t, K)));
        match q {
            b"ping" => Ok(vec![("id", me)]),
            b"find_node" => {
                let target = id("target").ok_or_else(|| anyhow!("no target"))?;
                Ok(vec![("id", me), ("nodes", closest(&target))])
            }
            b"get_peers" => {
                let hash = id("info_hash").ok_or_else(|| anyhow!("no info_hash"))?;
                let mut out = vec![("id", me), ("token", Value::Bytes(self.token(&from.ip()))), ("nodes", closest(&hash))];
                out.extend(self.stored(&hash));

                Ok(out)
            }
            b"announce_peer" => {
                let hash = id("info_hash").ok_or_else(|| anyhow!("no info_hash"))?;
                self.announced(hash, a, from)?;

                Ok(vec![("id", me)])
            }
            _ => bail!("unknown method"),
        }
    }

    fn stored(&self, hash: &Hash) -> Option<(&'static str, Value)> {
        let store = self.store.lock().unwrap();
        let values: Vec<Value> = store.get(hash).into_iter().flatten().map(|s| Value::Bytes(to_compact(&s.addr))).take(50).collect();
        if values.is_empty() {
            return None;
        }

        Some(("values", Value::List(values)))
    }

    fn announced(&self, hash: Hash, a: &Value, from: SocketAddr) -> Result<()> {
        if a.get("token").and_then(Value::bytes) != Some(&self.token(&from.ip())[..]) {
            bail!("bad token");
        }

        let implied = a.get("implied_port").and_then(Value::int) == Some(1);
        let port = a.get("port").and_then(Value::int).and_then(|p| u16::try_from(p).ok()).unwrap_or(0);
        let port = match implied {
            true => from.port(),
            false => port,
        };
        self.remember(hash, SocketAddr::new(from.ip(), port));

        Ok(())
    }

    fn remember(&self, hash: Hash, addr: SocketAddr) {
        let mut store = self.store.lock().unwrap();
        if store.len() > 2000 && !store.contains_key(&hash) {
            return;
        }

        let list = store.entry(hash).or_default();
        list.retain(|s| s.addr != addr && s.at.elapsed() < Duration::from_secs(1800));
        list.push(Stored { addr, at: Instant::now() });
        if list.len() > 100 {
            list.drain(..list.len() - 100);
        }
    }

    async fn answer(&self, v: &Value, tid: &[u8], from: SocketAddr) {
        let empty = Value::Dict(Default::default());
        let a = v.get("a").unwrap_or(&empty);
        let q = v.get("q").and_then(Value::bytes).unwrap_or(b"");
        if let Some(id) = a.get("id").and_then(Value::bytes).and_then(|b| <Hash>::try_from(b).ok()) {
            self.table.lock().unwrap().insert(id, from);
        }

        let body = match self.reply(q, a, from) {
            Ok(r) => vec![("t", Value::Bytes(tid.to_vec())), ("y", bencode::text("r")), ("r", bencode::dict(r))],
            Err(e) => vec![("t", Value::Bytes(tid.to_vec())), ("y", bencode::text("e")), ("e", Value::List(vec![Value::Int(203), bencode::text(&e.to_string())]))],
        };
        let _ = self.sock.send_to(&bencode::dict(body).encode(), from).await;
    }

    async fn query(&self, addr: SocketAddr, q: &str, mut args: Vec<(&str, Value)>) -> Result<Value> {
        let tid = self.tid.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(tid, tx);
        args.push(("id", Value::Bytes(self.id.to_vec())));
        let msg = bencode::dict(vec![("t", Value::Bytes(tid.to_be_bytes().to_vec())), ("y", bencode::text("q")), ("q", bencode::text(q)), ("a", bencode::dict(args))]);
        self.sock.send_to(&msg.encode(), addr).await?;

        let res = tokio::time::timeout(Duration::from_secs(3), rx).await;
        self.pending.lock().unwrap().remove(&tid);
        let r = match res {
            Ok(Ok(r)) => r,
            _ => {
                self.table.lock().unwrap().failed(&addr);
                bail!("no reply from {addr}");
            }
        };
        if let Some(id) = r.get("id").and_then(Value::bytes).and_then(|b| <Hash>::try_from(b).ok()) {
            self.table.lock().unwrap().insert(id, addr);
        }

        Ok(r)
    }

    async fn routers() -> Vec<SocketAddr> {
        let mut out = Vec::new();
        for r in ROUTERS {
            let found = tokio::time::timeout(Duration::from_secs(5), lookup_host(*r)).await;
            if let Ok(Ok(addrs)) = found {
                out.extend(addrs.filter(SocketAddr::is_ipv4).take(1));
            }
        }

        out
    }

    pub async fn bootstrap(self: &Arc<Self>, saved: Vec<SocketAddr>) {
        let mut seeds = saved;
        seeds.extend(Dht::routers().await);
        let mut l = Lookup::new(self.id, "find_node");
        for addr in seeds {
            l.cands.push(([0xff; 20], addr));
        }

        self.run(&mut l, &|_| {}).await;
    }

    async fn run(self: &Arc<Self>, l: &mut Lookup, found: &(dyn Fn(Vec<SocketAddr>) + Send + Sync)) {
        let key = match l.query {
            "find_node" => "target",
            _ => "info_hash",
        };
        let mut set = JoinSet::new();
        let mut sent = 0;
        loop {
            while set.len() < ALPHA && sent < 150 {
                let (id, addr) = match l.next() {
                    Some(n) => n,
                    None => break,
                };
                sent += 1;
                let (me, q, target) = (self.clone(), l.query, l.target);
                set.spawn(async move { (id, addr, me.query(addr, q, vec![(key, Value::Bytes(target.to_vec()))]).await) });
            }

            let (id, addr, res) = match set.join_next().await {
                Some(Ok(r)) => r,
                Some(Err(_)) => continue,
                None => break,
            };
            let r = match res {
                Ok(r) => r,
                Err(_) => continue,
            };
            let real = r.get("id").and_then(Value::bytes).and_then(|b| <Hash>::try_from(b).ok()).unwrap_or(id);
            let fresh = l.take(real, addr, &r);
            if !fresh.is_empty() {
                found(fresh);
            }
        }
    }

    pub async fn get_peers(self: &Arc<Self>, hash: Hash, announce: Option<u16>, found: &(dyn Fn(Vec<SocketAddr>) + Send + Sync)) -> Vec<SocketAddr> {
        if self.node_count() == 0 {
            self.bootstrap(self.nodes()).await;
        }

        let start: Vec<(Hash, SocketAddr)> = self.table.lock().unwrap().closest(&hash, K * 2).into_iter().map(|n| (n.id, n.addr)).collect();
        let mut l = Lookup::new(hash, "get_peers");
        start.into_iter().for_each(|(id, addr)| l.add(id, addr));
        self.run(&mut l, found).await;

        if let Some(port) = announce {
            self.announce(&hash, port, &mut l.answered).await;
        }

        l.peers.into_iter().collect()
    }

    async fn announce(self: &Arc<Self>, hash: &Hash, port: u16, answered: &mut [(Hash, SocketAddr, Option<Vec<u8>>)]) {
        answered.sort_by_key(|(id, _, _)| distance(id, hash));
        let mut set = JoinSet::new();
        for (_, addr, token) in answered.iter().filter(|(_, _, t)| t.is_some()).take(K) {
            let args = vec![
                ("info_hash", Value::Bytes(hash.to_vec())),
                ("port", Value::Int(port as i64)),
                ("token", Value::Bytes(token.clone().unwrap_or_default())),
                ("implied_port", Value::Int(0)),
            ];
            let (me, addr) = (self.clone(), *addr);
            set.spawn(async move { me.query(addr, "announce_peer", args).await });
        }

        while set.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_by_distance() {
        let own = [0u8; 20];
        let mut far = [0u8; 20];
        far[0] = 0x80;
        assert_eq!(bucket_of(&own, &far), 0);
        let mut near = [0u8; 20];
        near[19] = 1;
        assert_eq!(bucket_of(&own, &near), 159);
    }

    #[test]
    fn node_round_trip() {
        let n = Node { id: [3; 20], addr: "10.1.2.3:4000".parse().unwrap(), seen: Instant::now(), fails: 0 };
        assert_eq!(parse_nodes(&compact_nodes(std::slice::from_ref(&n))), vec![(n.id, n.addr)]);
    }

    #[tokio::test]
    async fn full_peer_list_keeps_the_newest_announcers() {
        let d = Dht::start(0, None).await.unwrap();
        let hash = [5u8; 20];
        let peer = |i: u16| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, (i >> 8) as u8, i as u8)), 6881);
        for i in 0..100 {
            d.remember(hash, peer(i));
        }

        d.remember(hash, peer(0));
        d.remember(hash, peer(100));
        let store = d.store.lock().unwrap();
        let list: Vec<SocketAddr> = store[&hash].iter().map(|s| s.addr).collect();
        assert_eq!(list.len(), 100);
        assert!(list.contains(&peer(0)), "a peer that announced again was dropped");
        assert!(list.contains(&peer(100)), "a new peer was dropped");
        assert!(!list.contains(&peer(1)), "the oldest peer should make room");
    }

    #[tokio::test]
    async fn local_nodes_share_peers() {
        let a = Dht::start(0, None).await.unwrap();
        let b = Dht::start(0, None).await.unwrap();
        let c = Dht::start(0, None).await.unwrap();
        let local = |d: &Arc<Dht>| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), d.port());
        a.query(local(&b), "ping", vec![]).await.unwrap();
        c.query(local(&b), "ping", vec![]).await.unwrap();
        b.query(local(&a), "ping", vec![]).await.unwrap();
        b.query(local(&c), "ping", vec![]).await.unwrap();

        let hash = [9u8; 20];
        assert!(a.get_peers(hash, Some(7777), &|_| {}).await.is_empty());
        let seen = std::sync::Mutex::new(Vec::new());
        let found = c.get_peers(hash, None, &|p| seen.lock().unwrap().extend(p)).await;
        assert_eq!(*seen.lock().unwrap(), found);
        assert_eq!(found, vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7777)]);
    }
}

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::dht::Dht;
use crate::ext::{self, ExtHandshake, MetaFetch};
use crate::metainfo::{Hash, Metainfo, torrent_path};
use crate::mse::{Encryption, Link};
use crate::picker::{Bitfield, Block, Picker};
use crate::stats::{Limiter, Rate};
use crate::storage::Storage;
use crate::tracker::{self, Announce, Event};
use crate::wire::{self, Handshake, Message};

pub type Id = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Metadata,
    Checking,
    Downloading,
    Seeding,
    Paused,
    Error,
}

pub struct Ctx {
    pub peer_id: [u8; 20],
    pub port: u16,
    pub dht: Option<Arc<Dht>>,
    pub http: reqwest::Client,
    pub down: Limiter,
    pub up: Limiter,
    pub max_peers: AtomicUsize,
    pub data_dir: PathBuf,
    pub encryption: Mutex<Encryption>,
}

impl Ctx {
    pub fn encryption(&self) -> Encryption {
        *self.encryption.lock().unwrap()
    }
}

pub enum Cmd {
    Send(Message),
    Choke(bool),
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Tracker,
    Dht,
    Pex,
    Incoming,
    Manual,
}

pub struct PeerState {
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub id: [u8; 20],
    pub incoming: bool,
    pub encrypted: bool,
    pub client: String,
    pub bits: Option<Bitfield>,
    pub raw_bits: Option<Vec<u8>>,
    pub raw_have: Vec<u32>,
    pub am_choking: bool,
    pub am_interested: bool,
    pub peer_choking: bool,
    pub peer_interested: bool,
    pub ext: ExtHandshake,
    pub requests: HashMap<Block, Instant>,
    pub meta_wait: Option<(Instant, usize)>,
    pub down: Rate,
    pub up: Rate,
    pub since: Instant,
    pub snubbed: bool,
    pub optimistic: bool,
}

impl PeerState {
    pub fn listen_addr(&self, addr: SocketAddr) -> Option<SocketAddr> {
        if !self.incoming {
            return Some(addr);
        }

        self.ext.port.map(|p| SocketAddr::new(addr.ip(), p))
    }
}

struct Known {
    fails: u32,
    next: Instant,
    id: Option<[u8; 20]>,
}

impl Known {
    fn new() -> Known {
        Known { fails: 0, next: Instant::now(), id: None }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TrackerState {
    pub url: String,
    pub status: String,
    pub peers: usize,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub next: Option<Instant>,
    pub ok: bool,
}

pub struct State {
    pub name: String,
    pub save: PathBuf,
    pub meta: Option<Arc<Metainfo>>,
    pub storage: Option<Arc<Storage>>,
    pub picker: Option<Picker>,
    pub status: Status,
    pub error: Option<String>,
    pub peers: HashMap<SocketAddr, PeerState>,
    connecting: HashSet<SocketAddr>,
    known: HashMap<SocketAddr, Known>,
    pub trackers: Vec<TrackerState>,
    pub fetch: HashMap<usize, MetaFetch>,
    pub wanted: Vec<bool>,
    pub down: Rate,
    pub up: Rate,
    pub uploaded_before: u64,
    pub downloaded_before: u64,
    pub wasted: u64,
    pub hash_fails: u32,
    pub checked: usize,
    pub added: u64,
    pub completed: Option<u64>,
    pub paused: bool,
    pub resume: Option<Bitfield>,
    token: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    running: bool,
}

impl State {
    pub fn known_count(&self) -> usize {
        self.known.len()
    }

    fn set_meta(&mut self, meta: Metainfo) {
        let n = meta.info.piece_count();
        self.name = meta.info.name.clone();
        self.wanted = vec![true; meta.info.files.len()];
        self.storage = Some(Arc::new(Storage::new(&self.save, meta.info.clone())));
        self.fetch.clear();
        for p in self.peers.values_mut() {
            convert_bits(p, n);
        }

        self.meta = Some(Arc::new(meta));
    }
}

pub struct Torrent {
    pub id: Id,
    pub info_hash: Hash,
    pub ctx: Arc<Ctx>,
    st: Mutex<State>,
    announce_now: Notify,
}

pub struct Restore {
    pub name: String,
    pub save: PathBuf,
    pub meta: Option<Metainfo>,
    pub trackers: Vec<String>,
    pub peers: Vec<SocketAddr>,
    pub resume: Option<Bitfield>,
    pub wanted: Vec<bool>,
    pub uploaded: u64,
    pub downloaded: u64,
    pub added: u64,
    pub completed: Option<u64>,
    pub paused: bool,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn tracker_list(urls: &[String]) -> Vec<TrackerState> {
    let ok = |u: &&String| u.starts_with("http://") || u.starts_with("https://") || u.starts_with("udp://");

    urls.iter().filter(ok).map(|u| TrackerState { url: u.clone(), status: "Waiting".into(), ..Default::default() }).collect()
}

impl Torrent {
    pub fn new(id: Id, info_hash: Hash, ctx: Arc<Ctx>, r: Restore) -> Arc<Torrent> {
        let mut trackers = r.trackers;
        if let Some(m) = &r.meta {
            trackers.extend(m.trackers.iter().filter(|t| !trackers.contains(t)).cloned().collect::<Vec<_>>());
        }

        let files = r.meta.as_ref().map(|m| m.info.files.len()).unwrap_or(0);
        let wanted = match r.wanted.len() == files {
            true => r.wanted,
            false => vec![true; files],
        };
        let storage = r.meta.as_ref().map(|m| Arc::new(Storage::new(&r.save, m.info.clone())));
        let known = r.peers.into_iter().map(|a| (a, Known::new())).collect();
        let st = State {
            name: r.name,
            save: r.save,
            meta: r.meta.map(Arc::new),
            storage,
            picker: None,
            status: Status::Paused,
            error: None,
            peers: HashMap::new(),
            connecting: HashSet::new(),
            known,
            trackers: tracker_list(&trackers),
            fetch: HashMap::new(),
            wanted,
            down: Rate::default(),
            up: Rate::default(),
            uploaded_before: r.uploaded,
            downloaded_before: r.downloaded,
            wasted: 0,
            hash_fails: 0,
            checked: 0,
            added: r.added,
            completed: r.completed,
            paused: r.paused,
            resume: r.resume,
            token: CancellationToken::new(),
            tasks: Vec::new(),
            running: false,
        };

        Arc::new(Torrent { id, info_hash, ctx, st: Mutex::new(st), announce_now: Notify::new() })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap()
    }

    pub fn private(&self) -> bool {
        self.lock().meta.as_ref().is_some_and(|m| m.info.private)
    }

    pub fn start(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.running {
            return;
        }

        st.running = true;
        st.paused = false;
        st.error = None;
        st.token = CancellationToken::new();
        let token = st.token.clone();
        st.status = match st.meta.is_some() {
            true => Status::Checking,
            false => Status::Metadata,
        };
        let has_meta = st.meta.is_some();
        let urls: Vec<usize> = (0..st.trackers.len()).collect();
        drop(st);

        if has_meta {
            self.prepare();
        }

        let mut tasks = vec![tokio::spawn(self.clone().main_loop(token.clone()))];
        for idx in urls {
            tasks.push(tokio::spawn(self.clone().tracker_loop(idx, token.clone())));
        }

        if !self.private() && self.ctx.dht.is_some() {
            tasks.push(tokio::spawn(self.clone().dht_loop(token)));
        }

        self.lock().tasks.extend(tasks);
    }

    pub fn stop(&self, status: Status) -> Vec<JoinHandle<()>> {
        let mut st = self.lock();
        st.token.cancel();
        st.running = false;
        st.status = status;
        st.paused = status == Status::Paused;
        for p in st.peers.values() {
            let _ = p.tx.send(Cmd::Close);
        }

        st.connecting.clear();
        st.down.idle();
        st.up.idle();
        if let Some(s) = &st.storage {
            s.close();
        }

        if let Some(p) = &st.picker {
            st.resume = Some(p.have.clone());
        }

        std::mem::take(&mut st.tasks)
    }

    pub fn pause(&self) -> Vec<JoinHandle<()>> {
        self.stop(Status::Paused)
    }

    pub fn fail(&self, msg: String) {
        self.stop(Status::Error);
        self.lock().error = Some(msg);
    }

    pub fn recheck(self: &Arc<Self>) {
        let was_running = self.lock().running;
        self.stop(Status::Paused);
        let mut st = self.lock();
        st.picker = None;
        st.resume = None;
        let has_meta = st.meta.is_some();
        drop(st);
        if was_running {
            self.start();
            return;
        }

        if has_meta {
            self.prepare_paused();
        }
    }

    fn prepare_paused(self: &Arc<Self>) {
        self.lock().status = Status::Checking;
        self.prepare();
    }

    fn resume_valid(st: &State) -> bool {
        let (have, storage, meta) = match (&st.resume, &st.storage, &st.meta) {
            (Some(h), Some(s), Some(m)) => (h, s, m),
            _ => return false,
        };
        let sizes_ok = |i: usize| std::fs::metadata(storage.path(i)).map(|m| m.len() == meta.info.files[i].length).unwrap_or(false);
        let need: HashSet<usize> = have.ones().flat_map(|p| file_indexes(meta, p)).collect();

        have.len() == meta.info.piece_count() && need.into_iter().all(sizes_ok)
    }

    fn prepare(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.picker.is_some() {
            st.status = settle_status(&st);
            return;
        }

        if Torrent::resume_valid(&st) {
            let have = st.resume.clone().unwrap();
            self.install(&mut st, have);

            return;
        }

        let storage = st.storage.clone().unwrap();
        st.checked = 0;
        drop(st);
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            let have = storage.check(|i| me.lock().checked = i);
            let mut st = me.lock();
            if st.status == Status::Checking {
                me.install(&mut st, have);
                return;
            }

            st.resume = Some(have);
        });
    }

    fn install(&self, st: &mut State, have: Bitfield) {
        let info = &st.meta.as_ref().unwrap().info;
        let mut picker = Picker::new(info.piece_length, info.total, have.clone());
        picker.wanted = wanted_pieces(st.meta.as_ref().unwrap(), &st.wanted);
        for p in st.peers.values() {
            p.bits.iter().flat_map(Bitfield::ones).for_each(|i| picker.peer_has(i));
        }

        let msgs: Vec<u32> = have.ones().map(|i| i as u32).collect();
        for p in st.peers.values() {
            msgs.iter().for_each(|&i| {
                let _ = p.tx.send(Cmd::Send(Message::Have(i)));
            });
        }

        st.picker = Some(picker);
        st.resume = Some(have);
        if let Some(s) = &st.storage {
            s.touch_empty();
        }

        st.status = settle_status(st);
        if st.status == Status::Seeding && st.completed.is_none() {
            st.completed = Some(now_secs());
        }

        if !st.running {
            st.status = Status::Paused;
        }
    }

    pub fn set_wanted(&self, file: usize, on: bool) {
        let mut st = self.lock();
        if file >= st.wanted.len() {
            return;
        }

        st.wanted[file] = on;
        let mask = wanted_pieces(st.meta.as_ref().unwrap(), &st.wanted);
        if let Some(p) = st.picker.as_mut() {
            p.wanted = mask;
        }

        if !st.running || st.picker.is_none() {
            return;
        }

        let was = st.status;
        st.status = settle_status(&st);
        if was == Status::Seeding && st.status == Status::Downloading {
            let now = Instant::now();
            st.known.values_mut().filter(|k| k.fails == 0).for_each(|k| k.next = now);
        }
    }

    pub fn add_trackers(self: &Arc<Self>, urls: &[String]) {
        let mut st = self.lock();
        let first = st.trackers.len();
        for t in tracker_list(urls) {
            if !st.trackers.iter().any(|have| have.url == t.url) {
                st.trackers.push(t);
            }
        }

        if !st.running {
            return;
        }

        for idx in first..st.trackers.len() {
            let task = tokio::spawn(self.clone().tracker_loop(idx, st.token.clone()));
            st.tasks.push(task);
        }
    }

    pub fn add_peers(&self, list: &[SocketAddr]) {
        let mut st = self.lock();
        for a in list {
            if a.port() == 0 || a.ip().is_unspecified() || st.known.len() > 3000 {
                continue;
            }

            st.known.entry(*a).or_insert_with(Known::new);
        }
    }

    pub fn known_peers(&self) -> Vec<SocketAddr> {
        let st = self.lock();
        let mut out: Vec<SocketAddr> = st.peers.iter().filter_map(|(a, p)| p.listen_addr(*a)).collect();
        out.extend(st.known.iter().filter(|(_, k)| k.fails == 0).map(|(a, _)| *a).take(100));
        out.truncate(150);

        out
    }

    async fn main_loop(self: Arc<Self>, token: CancellationToken) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut last = Instant::now();
        for n in 0u64.. {
            tokio::select! {
                _ = token.cancelled() => return,
                _ = tick.tick() => {}
            }

            let secs = last.elapsed().as_secs_f64();
            last = Instant::now();
            self.update_rates(secs);
            self.connect_more();
            if n % 10 == 0 {
                self.choke(n % 30 == 0);
            }

            if n % 60 == 20 {
                self.send_pex();
            }
        }
    }

    fn update_rates(&self, secs: f64) {
        let mut st = self.lock();
        st.down.tick(secs);
        st.up.tick(secs);
        for p in st.peers.values_mut() {
            p.down.tick(secs);
            p.up.tick(secs);
        }
    }

    fn wants_peers(st: &State) -> bool {
        matches!(st.status, Status::Metadata | Status::Downloading | Status::Seeding)
    }

    fn connect_more(self: &Arc<Self>) {
        let mut st = self.lock();
        if !Torrent::wants_peers(&st) {
            return;
        }

        let max = self.ctx.max_peers.load(Ordering::Relaxed);
        let room = max.saturating_sub(st.peers.len() + st.connecting.len()).min(30usize.saturating_sub(st.connecting.len()));
        let now = Instant::now();
        let linked: HashSet<[u8; 20]> = st.peers.values().map(|p| p.id).chain([self.ctx.peer_id]).collect();
        let busy = |a: &SocketAddr| st.peers.contains_key(a) || st.connecting.contains(a);
        let reached = |k: &Known| k.id.is_some_and(|id| linked.contains(&id));
        let mut ready: Vec<(u32, SocketAddr)> = st.known.iter().filter(|(a, k)| k.next <= now && !busy(a) && !reached(k)).map(|(a, k)| (k.fails, *a)).collect();
        ready.sort_unstable();
        for (_, addr) in ready.into_iter().take(room) {
            st.connecting.insert(addr);
            tokio::spawn(self.clone().connect(addr));
        }
    }

    async fn connect(self: Arc<Self>, addr: SocketAddr) {
        let token = self.lock().token.clone();
        let res = tokio::select! {
            r = self.clone().dial(addr) => r,
            _ = token.cancelled() => Err(anyhow!("stopped")),
        };
        self.lock().connecting.remove(&addr);
        let (link, hs) = match res {
            Ok(r) => r,
            Err(_) if token.is_cancelled() => return,
            Err(_) => return self.forget(addr, false),
        };
        crate::peer::run(self, link, addr, hs, false, token).await;
    }

    async fn dial(self: Arc<Self>, addr: SocketAddr) -> Result<(Link, Handshake)> {
        let policy = self.ctx.encryption();
        let first = self.handshake(tcp(addr).await?, policy != Encryption::Off).await;
        if first.is_ok() || policy != Encryption::Prefer {
            return first;
        }

        self.handshake(tcp(addr).await?, false).await
    }

    async fn handshake(&self, mut link: Link, encrypt: bool) -> Result<(Link, Handshake)> {
        let work = async {
            if encrypt {
                link.initiate(&self.info_hash).await?;
            }

            link.send(&self.our_handshake().to_bytes()).await?;
            link.read_handshake().await
        };
        let theirs = tokio::time::timeout(Duration::from_secs(10), work).await??;
        if theirs.info_hash != self.info_hash {
            return Err(anyhow!("peer is serving a different torrent"));
        }

        Ok((link, theirs))
    }

    pub fn our_handshake(&self) -> Handshake {
        Handshake { info_hash: self.info_hash, peer_id: self.ctx.peer_id, extensions: true, dht: self.ctx.dht.is_some() }
    }

    pub fn accept(self: &Arc<Self>, mut link: Link, hs: Handshake, addr: SocketAddr) {
        let st = self.lock();
        let room = st.peers.len() < self.ctx.max_peers.load(Ordering::Relaxed) + 10;
        if !st.running || !room || !Torrent::wants_peers(&st) {
            return;
        }

        let token = st.token.clone();
        drop(st);
        let me = self.clone();
        tokio::spawn(async move {
            let ours = me.our_handshake().to_bytes();
            if link.send(&ours).await.is_ok() {
                crate::peer::run(me, link, addr, hs, true, token).await;
            }
        });
    }

    pub fn forget(&self, addr: SocketAddr, was_good: bool) {
        let mut st = self.lock();
        let seeding = st.status == Status::Seeding;
        let k = st.known.entry(addr).or_insert_with(Known::new);
        k.fails = match was_good {
            true => 0,
            false => k.fails + 1,
        };
        let backoff = 30u64 << k.fails.min(6);
        let extra = seeding as u64 * 600;
        k.next = Instant::now() + Duration::from_secs(backoff + extra);
        if k.fails > 8 {
            st.known.remove(&addr);
        }
    }

    pub fn register(&self, addr: SocketAddr, hs: &Handshake, link: &Link, incoming: bool, tx: mpsc::UnboundedSender<Cmd>) -> bool {
        let mut st = self.lock();
        if let (false, Some(k)) = (incoming, st.known.get_mut(&addr)) {
            k.id = Some(hs.peer_id);
        }

        let dup = st.peers.contains_key(&addr) || st.peers.values().any(|p| p.id == hs.peer_id);
        if dup || hs.peer_id == self.ctx.peer_id || !st.running {
            return false;
        }

        let bits = st.meta.as_ref().map(|m| Bitfield::new(m.info.piece_count()));
        st.peers.insert(addr, PeerState {
            tx,
            id: hs.peer_id,
            incoming,
            encrypted: link.encrypted(),
            client: wire::client_name(&hs.peer_id),
            bits,
            raw_bits: None,
            raw_have: Vec::new(),
            am_choking: true,
            am_interested: false,
            peer_choking: true,
            peer_interested: false,
            ext: ExtHandshake::default(),
            requests: HashMap::new(),
            meta_wait: None,
            down: Rate::default(),
            up: Rate::default(),
            since: Instant::now(),
            snubbed: false,
            optimistic: false,
        });

        true
    }

    pub fn unregister(&self, addr: SocketAddr, stopped: bool) {
        let mut st = self.lock();
        let peer = match st.peers.remove(&addr) {
            Some(p) => p,
            None => return,
        };
        let useful = peer.since.elapsed() > Duration::from_secs(30) || peer.down.total > 0;
        if let Some(pk) = st.picker.as_mut() {
            peer.requests.keys().for_each(|b| pk.release(b));
            if let Some(bits) = &peer.bits {
                pk.peer_gone(bits);
            }
        }

        if let (true, Some(k)) = (useful, st.known.get_mut(&addr)) {
            k.fails = 0;
        }

        drop(st);
        if !peer.incoming && !stopped {
            self.forget(addr, useful);
        }
    }

    fn choke(&self, rotate: bool) {
        let mut st = self.lock();
        let seeding = st.status == Status::Seeding;
        let mut ranked: Vec<(u64, SocketAddr)> = st.peers.iter().filter(|(_, p)| p.peer_interested).map(|(a, p)| (rate_for(p, seeding), *a)).collect();
        ranked.sort_unstable_by(|a, b| b.cmp(a));
        let mut keep: HashSet<SocketAddr> = ranked.iter().take(4).map(|(_, a)| *a).collect();
        let current = st.peers.iter().find(|(_, p)| p.optimistic).map(|(a, _)| *a);
        let optimistic = match (rotate, current) {
            (false, Some(a)) => Some(a),
            _ => {
                let rest: Vec<SocketAddr> = ranked.iter().map(|(_, a)| *a).filter(|a| !keep.contains(a)).collect();
                rest.get(rand::random_range(0..rest.len().max(1))).copied()
            }
        };
        keep.extend(optimistic);

        for (a, p) in st.peers.iter_mut() {
            p.optimistic = Some(*a) == optimistic;
            let unchoke = keep.contains(a);
            if unchoke == !p.am_choking {
                continue;
            }

            p.am_choking = !unchoke;
            let _ = p.tx.send(Cmd::Choke(!unchoke));
        }
    }

    fn send_pex(&self) {
        let st = self.lock();
        if st.meta.as_ref().is_some_and(|m| m.info.private) {
            return;
        }

        let all: Vec<SocketAddr> = st.peers.iter().filter_map(|(a, p)| p.listen_addr(*a)).collect();
        for (addr, p, id) in st.peers.iter().filter_map(|(a, p)| p.ext.pex.map(|id| (a, p, id))) {
            let others: Vec<SocketAddr> = all.iter().filter(|a| *a != addr).take(50).copied().collect();
            let payload = ext::pex_message(&others, &[]);
            let _ = p.tx.send(Cmd::Send(Message::Extended { id, payload }));
        }
    }

    fn announce_info(&self) -> Announce {
        let st = self.lock();
        let left = match (&st.picker, &st.meta) {
            (Some(p), _) => p.left(),
            (None, Some(m)) => m.info.total,
            _ => 1,
        };
        let event = match st.status {
            Status::Seeding => Event::Completed,
            _ => Event::None,
        };

        Announce { info_hash: self.info_hash, peer_id: self.ctx.peer_id, port: self.ctx.port, uploaded: st.up.total, downloaded: st.down.total, left, event }
    }

    async fn tracker_loop(self: Arc<Self>, idx: usize, token: CancellationToken) {
        let url = self.lock().trackers[idx].url.clone();
        while self.lock().status == Status::Checking {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                _ = token.cancelled() => return,
            }
        }

        let mut event = Event::Started;
        let mut fails = 0u32;
        let mut done_sent = self.lock().status == Status::Seeding;
        loop {
            let mut a = self.announce_info();
            let completed_now = a.event == Event::Completed && !done_sent;
            a.event = match (event, completed_now) {
                (Event::Started, _) => Event::Started,
                (_, true) => Event::Completed,
                _ => Event::None,
            };
            done_sent |= a.event == Event::Completed || a.left == 0;
            self.lock().trackers[idx].status = "Announcing".into();
            let res = tokio::select! {
                r = tracker::announce(&self.ctx.http, &url, &a) => r,
                _ = token.cancelled() => break,
            };
            let wait = self.tracker_result(idx, res, &mut fails);
            event = Event::None;
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.announce_now.notified() => {}
                _ = token.cancelled() => break,
            }
        }

        let mut a = self.announce_info();
        a.event = Event::Stopped;
        let _ = tokio::time::timeout(Duration::from_secs(4), tracker::announce(&self.ctx.http, &url, &a)).await;
    }

    fn tracker_result(&self, idx: usize, res: Result<tracker::Response>, fails: &mut u32) -> Duration {
        let mut st = self.lock();
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                *fails += 1;
                let wait = Duration::from_secs((30u64 << (*fails).min(5)).min(1800));
                let t = &mut st.trackers[idx];
                t.status = e.to_string();
                t.ok = false;
                t.next = Some(Instant::now() + wait);

                return wait;
            }
        };
        *fails = 0;
        let few = st.peers.len() < 10 && st.status != Status::Seeding;
        let wait = Duration::from_secs(match few {
            true => r.interval.min(300),
            false => r.interval,
        });
        let t = &mut st.trackers[idx];
        t.status = "Working".into();
        t.ok = true;
        t.peers = r.peers.len();
        t.seeders = r.seeders;
        t.leechers = r.leechers;
        t.next = Some(Instant::now() + wait);
        drop(st);
        self.add_peers(&r.peers);

        wait
    }

    async fn dht_loop(self: Arc<Self>, token: CancellationToken) {
        let dht = self.ctx.dht.clone().unwrap();
        for _ in 0..10 {
            if dht.node_count() >= 8 || token.is_cancelled() {
                break;
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        for round in 0u32.. {
            let me = self.clone();
            let report = move |p: Vec<SocketAddr>| me.add_peers(&p);
            tokio::select! {
                _ = dht.get_peers(self.info_hash, Some(self.ctx.port), &report) => {}
                _ = token.cancelled() => return,
            }

            let hungry = self.lock().peers.len() < 15 && round < 6;
            let wait = match hungry {
                true => 15,
                false => 600,
            };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                _ = token.cancelled() => return,
            }
        }
    }

    pub fn piece_done(self: &Arc<Self>, index: u32, ok: bool) {
        let mut st = self.lock();
        let pk = match st.picker.as_mut() {
            Some(pk) => pk,
            None => return,
        };
        pk.verified(index, ok);
        let size = st.meta.as_ref().unwrap().info.piece_size(index as usize);
        if !ok {
            st.hash_fails += 1;
            st.wasted += size;

            return;
        }

        for p in st.peers.values() {
            let _ = p.tx.send(Cmd::Send(Message::Have(index)));
        }

        if !st.running {
            if settle_status(&st) == Status::Seeding && st.completed.is_none() {
                st.completed = Some(now_secs());
            }

            return;
        }

        let was = st.status;
        st.status = settle_status(&st);
        if was == Status::Downloading && st.status == Status::Seeding {
            st.completed = Some(now_secs());
            st.down.idle();
            st.resume = st.picker.as_ref().map(|p| p.have.clone());
            self.announce_now.notify_waiters();
            self.drop_seeds(&st);
        }
    }

    fn drop_seeds(&self, st: &State) {
        for p in st.peers.values() {
            if p.bits.as_ref().is_some_and(Bitfield::all) {
                let _ = p.tx.send(Cmd::Close);
            }
        }
    }

    pub fn metadata_ready(self: &Arc<Self>, raw: Vec<u8>) {
        let mut st = self.lock();
        if st.meta.is_some() {
            return;
        }

        let urls: Vec<String> = st.trackers.iter().map(|t| t.url.clone()).collect();
        let meta = match Metainfo::from_info(&raw, urls) {
            Ok(m) => m,
            Err(e) => {
                st.fetch.clear();
                st.error = Some(format!("Bad metadata: {e}"));

                return;
            }
        };
        let _ = std::fs::write(torrent_path(&self.ctx.data_dir, &self.info_hash), meta.to_bytes());
        st.set_meta(meta);
        st.status = Status::Checking;
        drop(st);
        self.prepare();
    }

    pub fn fill_in(self: &Arc<Self>, r: &Restore, paused: bool) -> bool {
        let mut st = self.lock();
        let meta = match (&st.meta, &r.meta) {
            (None, Some(m)) => m.clone(),
            _ => return false,
        };
        st.save = r.save.clone();
        st.set_meta(meta);
        drop(st);
        self.stop(Status::Paused);
        self.add_trackers(&r.trackers);
        if !paused {
            self.start();
        }

        true
    }
}

async fn tcp(addr: SocketAddr) -> Result<Link> {
    let stream = tokio::time::timeout(Duration::from_secs(8), TcpStream::connect(addr)).await??;
    stream.set_nodelay(true)?;

    Ok(Link::new(stream))
}

pub fn convert_bits(p: &mut PeerState, n: usize) {
    let mut bits = p.raw_bits.take().and_then(|b| Bitfield::from_bytes(&b, n)).unwrap_or_else(|| Bitfield::new(n));
    for i in p.raw_have.drain(..) {
        bits.set(i as usize, true);
    }

    p.bits = Some(bits);
}

fn rate_for(p: &PeerState, seeding: bool) -> u64 {
    match seeding {
        true => p.up.get(),
        false => p.down.get(),
    }
}

fn file_indexes(meta: &Metainfo, piece: usize) -> Vec<usize> {
    (0..meta.info.files.len()).filter(|&f| meta.info.file_pieces(f).contains(&piece)).collect()
}

pub fn wanted_pieces(meta: &Metainfo, wanted: &[bool]) -> Bitfield {
    let mut mask = Bitfield::new(meta.info.piece_count());
    for (f, _) in wanted.iter().enumerate().filter(|(_, w)| **w) {
        meta.info.file_pieces(f).for_each(|i| mask.set(i, true));
    }

    mask
}

pub fn settle_status(st: &State) -> Status {
    match st.picker.as_ref().map(Picker::finished) {
        Some(true) => Status::Seeding,
        Some(false) => Status::Downloading,
        None => st.status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn piece_checked_after_stopping_leaves_the_status_alone() {
        let dir = std::env::temp_dir().join(format!("peerless-stopped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), vec![7u8; 32 * 1024]).unwrap();
        let meta = crate::metainfo::create(&dir.join("a.bin"), 16 * 1024, vec![]).unwrap();

        let ctx = Arc::new(Ctx {
            peer_id: wire::make_peer_id(),
            port: 1,
            dht: None,
            http: reqwest::Client::new(),
            down: Limiter::default(),
            up: Limiter::default(),
            max_peers: AtomicUsize::new(10),
            data_dir: dir.clone(),
            encryption: Mutex::new(Encryption::Off),
        });
        let r = Restore {
            name: meta.info.name.clone(),
            save: dir.join("dl"),
            meta: Some(meta.clone()),
            trackers: vec![],
            peers: vec![],
            resume: Some(Bitfield::new(2)),
            wanted: vec![],
            uploaded: 0,
            downloaded: 0,
            added: 0,
            completed: None,
            paused: false,
        };
        let t = Torrent::new(1, meta.info_hash, ctx, r);
        t.start();
        assert_eq!(t.view().status, Status::Downloading);

        t.pause();
        t.piece_done(0, true);
        assert_eq!(t.view().status, Status::Paused, "a paused torrent went back to active");
        assert_eq!(t.view().done, 16 * 1024);

        t.fail("Disk full".into());
        t.piece_done(1, true);
        assert_eq!(t.view().status, Status::Error, "a disk error was hidden");
        assert!(t.view().completed.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

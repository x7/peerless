use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::runtime::Handle;

use crate::dht::Dht;
use crate::magnet::Magnet;
use crate::mse::{Encryption, Link};
use crate::portmap::{Forward, PortMap};
use crate::metainfo::{Hash, Metainfo, decode_hex, hex, parse_hex, torrent_path};
use crate::picker::Bitfield;
use crate::stats::Limiter;
use crate::torrent::{Ctx, Id, Restore, Status, Torrent, now_secs};
use crate::view::{Detail, View};
use crate::wire::{self, Handshake};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub download_dir: PathBuf,
    pub port: u16,
    pub max_peers: usize,
    pub down_limit: u64,
    pub up_limit: u64,
    pub dht: bool,
    pub encryption: Encryption,
    pub port_forward: bool,
    pub theme: String,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));

        Settings { download_dir: home.join("Downloads"), port: 51820, max_peers: 60, down_limit: 0, up_limit: 0, dht: true, encryption: Encryption::Prefer, port_forward: true, theme: "light".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct Saved {
    info_hash: String,
    name: String,
    save: PathBuf,
    paused: bool,
    trackers: Vec<String>,
    peers: Vec<String>,
    uploaded: u64,
    downloaded: u64,
    added: u64,
    completed: Option<u64>,
    have: Option<String>,
    wanted: Vec<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct DhtState {
    id: String,
    nodes: Vec<String>,
}

pub enum Source {
    File(Vec<u8>),
    Magnet(String),
}

#[derive(Debug, Clone, Default)]
pub struct Totals {
    pub down: u64,
    pub up: u64,
    pub peers: usize,
    pub dht_nodes: Option<usize>,
    pub port: u16,
    pub forward: Forward,
}

pub struct Session {
    ctx: Arc<Ctx>,
    rt: Handle,
    torrents: Mutex<Vec<Arc<Torrent>>>,
    next: AtomicU64,
    settings: Mutex<Settings>,
    dir: PathBuf,
    portmap: Option<Arc<PortMap>>,
}

fn read_json<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, path)?;

    Ok(())
}

pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"));

    base.or(home).unwrap_or_else(|| PathBuf::from(".")).join("peerless")
}

async fn bind(port: u16) -> Result<TcpListener> {
    let any = |p: u16| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p));
    if let Ok(l) = TcpListener::bind(any(port)).await {
        return Ok(l);
    }

    Ok(TcpListener::bind(any(0)).await?)
}

impl Session {
    pub async fn start(dir: PathBuf) -> Result<Arc<Session>> {
        std::fs::create_dir_all(dir.join("torrents")).with_context(|| format!("creating {}", dir.display()))?;
        let settings: Settings = match dir.join("settings.json").exists() {
            true => read_json(&dir.join("settings.json")),
            false => Settings::default(),
        };
        let listener = bind(settings.port).await?;
        let port = listener.local_addr()?.port();
        let dht = match settings.dht {
            true => Session::start_dht(&dir, port).await,
            false => None,
        };
        let ctx = Arc::new(Ctx {
            peer_id: wire::make_peer_id(),
            port,
            dht,
            http: reqwest::Client::builder().user_agent("Peerless/0.1.0").build()?,
            down: Limiter::default(),
            up: Limiter::default(),
            max_peers: AtomicUsize::new(settings.max_peers),
            data_dir: dir.clone(),
            encryption: Mutex::new(settings.encryption),
        });
        ctx.down.set(settings.down_limit * 1000);
        ctx.up.set(settings.up_limit * 1000);

        let portmap = match settings.port_forward {
            true => Some(Arc::new(PortMap::new(port, ctx.http.clone()))),
            false => None,
        };
        if let Some(pm) = portmap.clone() {
            tokio::spawn(async move { pm.run().await });
        }

        let s = Arc::new(Session { ctx, rt: Handle::current(), torrents: Mutex::new(Vec::new()), next: AtomicU64::new(1), settings: Mutex::new(settings), dir, portmap });
        s.restore();
        tokio::spawn(s.clone().accept_loop(listener));
        tokio::spawn(s.clone().save_loop());

        Ok(s)
    }

    async fn start_dht(dir: &Path, port: u16) -> Option<Arc<Dht>> {
        let saved: DhtState = read_json(&dir.join("dht.json"));
        let id = parse_hex(&saved.id);
        let dht = Dht::start(port, id).await.ok()?;
        let nodes: Vec<SocketAddr> = saved.nodes.iter().filter_map(|n| n.parse().ok()).collect();
        let boot = dht.clone();
        tokio::spawn(async move { boot.bootstrap(nodes).await });

        Some(dht)
    }

    pub fn port(&self) -> u16 {
        self.ctx.port
    }

    fn restore(&self) {
        let saved: Vec<Saved> = read_json(&self.dir.join("state.json"));
        for s in saved {
            if let Err(e) = self.restore_one(s) {
                eprintln!("peerless: skipped a saved torrent: {e}");
            }
        }
    }

    fn restore_one(&self, s: Saved) -> Result<()> {
        let hash = parse_hex(&s.info_hash).ok_or_else(|| anyhow!("bad info hash"))?;
        let file = torrent_path(&self.dir, &hash);
        let meta = std::fs::read(&file).ok().map(|b| Metainfo::parse(&b)).transpose()?;
        let pieces = meta.as_ref().map(|m| m.info.piece_count()).unwrap_or(0);
        let resume = s.have.as_deref().and_then(decode_hex).and_then(|b| Bitfield::from_bytes(&b, pieces));
        let r = Restore {
            name: s.name,
            save: s.save,
            meta,
            trackers: s.trackers,
            peers: s.peers.iter().filter_map(|p| p.parse().ok()).collect(),
            resume,
            wanted: s.wanted,
            uploaded: s.uploaded,
            downloaded: s.downloaded,
            added: s.added,
            completed: s.completed,
            paused: s.paused,
        };
        let paused = r.paused;
        let t = self.insert(hash, r);
        if !paused {
            t.start();
        }

        Ok(())
    }

    fn insert(&self, hash: Hash, r: Restore) -> Arc<Torrent> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let t = Torrent::new(id, hash, self.ctx.clone(), r);
        self.torrents.lock().unwrap().push(t.clone());

        t
    }

    fn find_hash(&self, hash: &Hash) -> Option<Arc<Torrent>> {
        self.torrents.lock().unwrap().iter().find(|t| t.info_hash == *hash).cloned()
    }

    fn get(&self, id: Id) -> Option<Arc<Torrent>> {
        self.torrents.lock().unwrap().iter().find(|t| t.id == id).cloned()
    }

    async fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        loop {
            let (stream, addr) = match listener.accept().await {
                Ok(c) => c,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let me = self.clone();
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let res = tokio::time::timeout(Duration::from_secs(10), me.incoming(Link::new(stream))).await;
                if let Ok(Ok((t, link, hs))) = res {
                    t.accept(link, hs, addr);
                }
            });
        }
    }

    async fn incoming(&self, mut link: Link) -> Result<(Arc<Torrent>, Link, Handshake)> {
        let policy = self.ctx.encryption();
        let plain = link.plain_handshake().await?;
        match (plain, policy) {
            (true, Encryption::Require) => bail!("plain connections are turned off"),
            (false, Encryption::Off) => bail!("encryption is turned off"),
            (false, _) => {
                let hashes: Vec<Hash> = self.torrents.lock().unwrap().iter().map(|t| t.info_hash).collect();
                link.respond(&hashes, policy).await?;
            }
            (true, _) => {}
        }

        let hs = link.read_handshake().await?;
        let t = self.find_hash(&hs.info_hash).ok_or_else(|| anyhow!("unknown torrent"))?;

        Ok((t, link, hs))
    }

    async fn save_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let _ = self.save();
        }
    }

    pub fn add(&self, src: Source, save: Option<PathBuf>, paused: bool) -> Result<Id> {
        let _rt = self.rt.enter();
        let save = save.unwrap_or_else(|| self.settings().download_dir);
        let (hash, r) = match src {
            Source::File(bytes) => self.parse_file(&bytes, save)?,
            Source::Magnet(uri) => from_magnet(&uri, save)?,
        };
        if let Some(t) = self.find_hash(&hash) {
            t.add_trackers(&r.trackers);
            bail!("\u{201c}{}\u{201d} is already in your list", t.view().name);
        }

        let t = self.insert(hash, r);
        if !paused {
            t.start();
        }

        let _ = self.save();

        Ok(t.id)
    }

    fn parse_file(&self, bytes: &[u8], save: PathBuf) -> Result<(Hash, Restore)> {
        let meta = Metainfo::parse(bytes)?;
        let hash = meta.info_hash;
        std::fs::write(torrent_path(&self.dir, &hash), meta.to_bytes())?;

        Ok((hash, restore_new(meta.info.name.clone(), save, Some(meta), Vec::new(), Vec::new())))
    }

    fn with<R>(&self, id: Id, f: impl FnOnce(&Arc<Torrent>) -> R) {
        let _rt = self.rt.enter();
        if let Some(t) = self.get(id) {
            f(&t);
        }
    }

    pub fn pause(&self, id: Id) {
        self.with(id, |t| t.pause());
    }

    pub fn resume(&self, id: Id) {
        self.with(id, |t| t.start());
    }

    pub fn recheck(&self, id: Id) {
        self.with(id, |t| t.recheck());
    }

    pub fn set_wanted(&self, id: Id, file: usize, on: bool) {
        self.with(id, |t| t.set_wanted(file, on));
    }

    pub fn add_peer(&self, id: Id, addr: SocketAddr) {
        self.with(id, |t| t.add_peers(&[addr]));
    }

    pub fn remove(&self, id: Id, delete_files: bool) {
        let t = match self.get(id) {
            Some(t) => t,
            None => return,
        };
        let _rt = self.rt.enter();
        t.stop(Status::Paused);
        self.torrents.lock().unwrap().retain(|x| x.id != id);
        let _ = std::fs::remove_file(torrent_path(&self.dir, &t.info_hash));
        let storage = t.lock().storage.clone();
        if let (true, Some(s)) = (delete_files, storage) {
            std::thread::spawn(move || s.delete_files());
        }

        let _ = self.save();
    }

    pub fn magnet(&self, id: Id) -> Option<String> {
        let t = self.get(id)?;
        let st = t.lock();
        let m = Magnet { info_hash: t.info_hash, name: Some(st.name.clone()), trackers: st.trackers.iter().map(|t| t.url.clone()).collect(), peers: Vec::new() };

        Some(m.to_uri())
    }

    pub fn torrent_file(&self, id: Id) -> Option<PathBuf> {
        let t = self.get(id)?;
        let p = torrent_path(&self.dir, &t.info_hash);

        p.exists().then_some(p)
    }

    pub fn views(&self) -> Vec<View> {
        let list = self.torrents.lock().unwrap().clone();

        list.iter().map(|t| t.view()).collect()
    }

    pub fn detail(&self, id: Id) -> Option<Detail> {
        self.get(id).map(|t| t.detail())
    }

    pub fn totals(&self) -> Totals {
        let list = self.torrents.lock().unwrap().clone();
        let views: Vec<View> = list.iter().map(|t| t.view()).collect();

        Totals {
            down: views.iter().map(|v| v.down).sum(),
            up: views.iter().map(|v| v.up).sum(),
            peers: views.iter().map(|v| v.peers).sum(),
            dht_nodes: self.ctx.dht.as_ref().map(|d| d.node_count()),
            port: self.ctx.port,
            forward: self.portmap.as_ref().map(|p| p.state()).unwrap_or_default(),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn set_settings(&self, s: Settings) {
        self.ctx.down.set(s.down_limit * 1000);
        self.ctx.up.set(s.up_limit * 1000);
        self.ctx.max_peers.store(s.max_peers.max(1), Ordering::Relaxed);
        *self.ctx.encryption.lock().unwrap() = s.encryption;
        *self.settings.lock().unwrap() = s;
        let _ = self.save();
    }

    pub fn save(&self) -> Result<()> {
        let list = self.torrents.lock().unwrap().clone();
        let saved: Vec<Saved> = list.iter().map(|t| saved(t)).collect();
        write_json(&self.dir.join("state.json"), &saved)?;
        write_json(&self.dir.join("settings.json"), &self.settings())?;
        if let Some(d) = &self.ctx.dht {
            let state = DhtState { id: hex(&d.id()), nodes: d.nodes().iter().map(|n| n.to_string()).collect() };
            write_json(&self.dir.join("dht.json"), &state)?;
        }

        Ok(())
    }

    pub async fn shutdown(&self) {
        let list = self.torrents.lock().unwrap().clone();
        let mut tasks = Vec::new();
        for t in &list {
            let paused = t.lock().paused;
            tasks.extend(t.stop(Status::Paused));
            t.lock().paused = paused;
        }

        let _ = self.save();
        let wait = async {
            for task in tasks {
                let _ = task.await;
            }

            if let Some(pm) = &self.portmap {
                pm.remove().await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(4), wait).await;
    }
}

fn restore_new(name: String, save: PathBuf, meta: Option<Metainfo>, trackers: Vec<String>, peers: Vec<SocketAddr>) -> Restore {
    Restore { name, save, meta, trackers, peers, resume: None, wanted: Vec::new(), uploaded: 0, downloaded: 0, added: now_secs(), completed: None, paused: false }
}

fn from_magnet(uri: &str, save: PathBuf) -> Result<(Hash, Restore)> {
    let m = Magnet::parse(uri)?;
    let name = m.name.clone().unwrap_or_else(|| hex(&m.info_hash));
    let peers = m.peers.iter().filter_map(|p| p.parse().ok()).collect();

    Ok((m.info_hash, restore_new(name, save, None, m.trackers, peers)))
}

fn saved(t: &Torrent) -> Saved {
    let peers: Vec<String> = t.known_peers().iter().take(60).map(|a| a.to_string()).collect();
    let st = t.lock();
    let have = st.picker.as_ref().map(|p| p.have.clone()).or_else(|| st.resume.clone());

    Saved {
        info_hash: hex(&t.info_hash),
        name: st.name.clone(),
        save: st.save.clone(),
        paused: st.paused || st.status == Status::Error,
        trackers: st.trackers.iter().map(|t| t.url.clone()).collect(),
        peers,
        uploaded: st.uploaded_before + st.up.total,
        downloaded: st.downloaded_before + st.down.total,
        added: st.added,
        completed: st.completed,
        have: have.map(|h| hex(h.bytes())),
        wanted: st.wanted.clone(),
    }
}

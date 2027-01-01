use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Instant;

use crate::metainfo::hex;
use crate::picker::{Bitfield, Picker};
use crate::torrent::{State, Status, Torrent};

#[derive(Debug, Clone)]
pub struct View {
    pub id: u64,
    pub name: String,
    pub hash: String,
    pub status: Status,
    pub error: Option<String>,
    pub size: u64,
    pub done: u64,
    pub progress: f32,
    pub down: u64,
    pub up: u64,
    pub peers: usize,
    pub seeds: usize,
    pub known: usize,
    pub eta: Option<u64>,
    pub uploaded: u64,
    pub downloaded: u64,
    pub wasted: u64,
    pub ratio: f32,
    pub save: PathBuf,
    pub added: u64,
    pub completed: Option<u64>,
    pub checking: f32,
    pub meta_parts: (usize, usize),
    pub private: bool,
    pub pieces: usize,
    pub piece_length: u64,
    pub comment: String,
    pub files: usize,
    pub hash_fails: u32,
}

#[derive(Debug, Clone)]
pub struct FileView {
    pub path: String,
    pub size: u64,
    pub done: u64,
    pub wanted: bool,
}

#[derive(Debug, Clone)]
pub struct PeerView {
    pub addr: SocketAddr,
    pub client: String,
    pub progress: f32,
    pub down: u64,
    pub up: u64,
    pub downloaded: u64,
    pub uploaded: u64,
    pub incoming: bool,
    pub encrypted: bool,
    pub choked: bool,
    pub choking: bool,
    pub interested: bool,
    pub interesting: bool,
    pub requests: usize,
}

#[derive(Debug, Clone)]
pub struct TrackerView {
    pub url: String,
    pub status: String,
    pub ok: bool,
    pub peers: usize,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub next_in: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceState {
    Missing,
    Partial,
    Have,
    Skipped,
}

#[derive(Debug, Clone)]
pub struct Detail {
    pub files: Vec<FileView>,
    pub peers: Vec<PeerView>,
    pub trackers: Vec<TrackerView>,
    pub pieces: Vec<PieceState>,
    pub availability: Vec<u32>,
}

fn piece_bytes(st: &State, pk: &Picker) -> (u64, u64) {
    let info = &st.meta.as_ref().unwrap().info;
    let mut size = 0;
    let mut done = 0;
    for i in (0..info.piece_count()).filter(|&i| pk.wanted.get(i)) {
        let s = info.piece_size(i);
        size += s;
        if pk.have.get(i) {
            done += s;
        }
    }

    (size, done)
}

fn sizes(st: &State) -> (u64, u64) {
    let total = st.meta.as_ref().map(|m| m.info.total).unwrap_or(0);
    let resume = st.resume.as_ref().filter(|_| st.picker.is_none());
    match (&st.picker, resume, &st.meta) {
        (Some(pk), _, _) => piece_bytes(st, pk),
        (None, Some(have), Some(m)) => (total, have.ones().map(|i| m.info.piece_size(i)).sum()),
        _ => (total, 0),
    }
}

fn ratio(up: u64, down: u64, size: u64) -> f32 {
    let base = down.max(size).max(1);

    up as f32 / base as f32
}

impl Torrent {
    pub fn view(&self) -> View {
        let st = self.lock();
        let (size, done) = sizes(&st);
        let down = st.down.get();
        let left = size.saturating_sub(done);
        let eta = match down > 0 && left > 0 && st.status == Status::Downloading {
            true => Some(left / down),
            false => None,
        };
        let meta = st.meta.as_ref();
        let pieces = meta.map(|m| m.info.piece_count()).unwrap_or(0);
        let uploaded = st.uploaded_before + st.up.total;
        let downloaded = st.downloaded_before + st.down.total;

        View {
            id: self.id,
            name: st.name.clone(),
            hash: hex(&self.info_hash),
            status: st.status,
            error: st.error.clone(),
            size,
            done,
            progress: done as f32 / size.max(1) as f32,
            down,
            up: st.up.get(),
            peers: st.peers.len(),
            seeds: st.peers.values().filter(|p| p.bits.as_ref().is_some_and(Bitfield::all)).count(),
            known: st.known_count(),
            eta,
            uploaded,
            downloaded,
            wasted: st.wasted,
            ratio: ratio(uploaded, downloaded, done),
            save: st.save.clone(),
            added: st.added,
            completed: st.completed,
            checking: st.checked as f32 / pieces.max(1) as f32,
            meta_parts: st.fetch.values().map(|f| (f.done(), f.total())).max().unwrap_or((0, 0)),
            private: meta.is_some_and(|m| m.info.private),
            pieces,
            piece_length: meta.map(|m| m.info.piece_length).unwrap_or(0),
            comment: meta.map(|m| m.comment.clone()).unwrap_or_default(),
            files: meta.map(|m| m.info.files.len()).unwrap_or(0),
            hash_fails: st.hash_fails,
        }
    }

    pub fn detail(&self) -> Detail {
        let st = self.lock();
        let n = st.meta.as_ref().map(|m| m.info.piece_count()).unwrap_or(0);

        Detail { files: files(&st), peers: peers(&st, n), trackers: trackers(&st), pieces: pieces(&st, n), availability: availability(&st, n) }
    }
}

fn files(st: &State) -> Vec<FileView> {
    let (meta, storage) = match (&st.meta, &st.storage) {
        (Some(m), Some(s)) => (m, s),
        _ => return Vec::new(),
    };
    let have = st.picker.as_ref().map(|p| p.have.clone()).or_else(|| st.resume.clone()).unwrap_or_else(|| Bitfield::new(meta.info.piece_count()));
    let done = storage.file_progress(&have);

    meta.info.files.iter().enumerate().map(|(i, f)| FileView { path: meta.info.display_path(i), size: f.length, done: done[i], wanted: st.wanted.get(i).copied().unwrap_or(true) }).collect()
}

fn peers(st: &State, n: usize) -> Vec<PeerView> {
    let mut out: Vec<PeerView> = st
        .peers
        .iter()
        .map(|(a, p)| PeerView {
            addr: *a,
            client: p.client.clone(),
            progress: p.bits.as_ref().map(|b| b.count() as f32 / n.max(1) as f32).unwrap_or(0.0),
            down: p.down.get(),
            up: p.up.get(),
            downloaded: p.down.total,
            uploaded: p.up.total,
            incoming: p.incoming,
            encrypted: p.encrypted,
            choked: p.peer_choking,
            choking: p.am_choking,
            interested: p.peer_interested,
            interesting: p.am_interested,
            requests: p.requests.len(),
        })
        .collect();
    out.sort_by(|a, b| (b.down + b.up).cmp(&(a.down + a.up)).then(a.addr.cmp(&b.addr)));

    out
}

fn trackers(st: &State) -> Vec<TrackerView> {
    let now = Instant::now();
    let next = |t: Option<Instant>| t.map(|t| t.saturating_duration_since(now).as_secs());

    st.trackers
        .iter()
        .map(|t| TrackerView { url: t.url.clone(), status: t.status.clone(), ok: t.ok, peers: t.peers, seeders: t.seeders, leechers: t.leechers, next_in: next(t.next) })
        .collect()
}

fn pieces(st: &State, n: usize) -> Vec<PieceState> {
    let pk = match &st.picker {
        Some(p) => p,
        None => {
            let have = st.resume.clone().unwrap_or_else(|| Bitfield::new(n));
            return (0..n).map(|i| if_have(have.get(i))).collect();
        }
    };
    let mut out: Vec<PieceState> = (0..n).map(|i| if_have(pk.have.get(i))).collect();
    for i in pk.in_progress() {
        out[i as usize] = PieceState::Partial;
    }

    for (i, s) in out.iter_mut().enumerate() {
        if *s == PieceState::Missing && !pk.wanted.get(i) {
            *s = PieceState::Skipped;
        }
    }

    out
}

fn if_have(have: bool) -> PieceState {
    match have {
        true => PieceState::Have,
        false => PieceState::Missing,
    }
}

fn availability(st: &State, n: usize) -> Vec<u32> {
    match &st.picker {
        Some(pk) => (0..n).map(|i| pk.availability(i)).collect(),
        None => vec![0; n],
    }
}

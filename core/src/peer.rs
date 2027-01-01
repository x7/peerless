use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use tokio::io::BufReader;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::ext::{self, ExtHandshake, MetaMsg};
use crate::mse::{Link, Reader, Writer};
use crate::picker::{Block, Received};
use crate::torrent::{Cmd, Ctx, PeerState, State, Torrent, convert_bits};
use crate::wire::{self, BLOCK, Handshake, Message};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub async fn run(t: Arc<Torrent>, link: Link, addr: SocketAddr, hs: Handshake, incoming: bool, token: CancellationToken) {
    let (tx, rx) = mpsc::unbounded_channel();
    if !t.register(addr, &hs, &link, incoming, tx) {
        return;
    }

    let conn = Conn { t: t.clone(), addr, out: Vec::new(), uploads: VecDeque::new(), verify: Vec::new(), interest: true };
    let _ = conn.drive(link, hs, rx, token.clone()).await;
    t.unregister(addr, token.is_cancelled());
}

async fn read_loop(rd: Reader, tx: mpsc::Sender<Message>, ctx: Arc<Ctx>) {
    let mut rd = BufReader::with_capacity(64 * 1024, rd);
    while let Ok(m) = wire::read_message(&mut rd).await {
        if let Message::Piece { data, .. } = &m {
            ctx.down.take(data.len()).await;
        }

        if tx.send(m).await.is_err() {
            return;
        }
    }
}

struct Conn {
    t: Arc<Torrent>,
    addr: SocketAddr,
    out: Vec<Message>,
    uploads: VecDeque<Block>,
    verify: Vec<u32>,
    interest: bool,
}

fn peer<'a>(st: &'a mut State, addr: &SocketAddr) -> Result<&'a mut PeerState> {
    st.peers.get_mut(addr).ok_or_else(|| anyhow!("peer is gone"))
}

impl Conn {
    async fn drive(mut self, link: Link, hs: Handshake, mut rx: mpsc::UnboundedReceiver<Cmd>, token: CancellationToken) -> Result<()> {
        let (rd, mut w) = link.split();
        let (mtx, mut mrx) = mpsc::channel(256);
        let _reader = AbortOnDrop(tokio::spawn(read_loop(rd, mtx, self.t.ctx.clone())));
        self.greet(&hs);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut last_in = Instant::now();
        let mut last_out = Instant::now();
        loop {
            tokio::select! {
                _ = token.cancelled() => return Ok(()),
                m = mrx.recv() => {
                    self.handle(m.ok_or_else(|| anyhow!("connection closed"))?)?;
                    last_in = Instant::now();
                }
                c = rx.recv() => self.command(c)?,
                _ = tick.tick() => self.tick(last_in)?,
            }

            self.fill()?;
            self.start_verify();
            self.serve(&mut w).await?;
            if last_out.elapsed() > Duration::from_secs(100) {
                self.out.push(Message::KeepAlive);
            }

            if !self.out.is_empty() {
                last_out = Instant::now();
            }

            for m in self.out.drain(..) {
                w.send(m.to_bytes()).await?;
            }

            w.flush().await?;
        }
    }

    fn greet(&mut self, hs: &Handshake) {
        let st = self.t.lock();
        let meta_size = st.meta.as_ref().map(|m| m.info.raw.len());
        if hs.extensions {
            self.out.push(Message::Extended { id: ext::HANDSHAKE, payload: ExtHandshake::ours(meta_size, self.t.ctx.port) });
        }

        let have = st.picker.as_ref().map(|p| &p.have).filter(|h| h.count() > 0);
        if let Some(h) = have {
            self.out.push(Message::Bitfield(h.bytes().to_vec()));
        }

        if hs.dht && self.t.ctx.dht.is_some() {
            self.out.push(Message::Port(self.t.ctx.port));
        }
    }

    fn command(&mut self, c: Option<Cmd>) -> Result<()> {
        match c {
            Some(Cmd::Send(m)) => self.out.push(m),
            Some(Cmd::Choke(true)) => {
                self.uploads.clear();
                self.out.push(Message::Choke);
            }
            Some(Cmd::Choke(false)) => self.out.push(Message::Unchoke),
            Some(Cmd::Close) | None => bail!("closed"),
        }

        self.interest = true;

        Ok(())
    }

    fn tick(&mut self, last_in: Instant) -> Result<()> {
        if last_in.elapsed() > Duration::from_secs(180) {
            bail!("peer went quiet");
        }

        let mut g = self.t.lock();
        let st = &mut *g;
        let p = peer(st, &self.addr)?;
        let stale: Vec<Block> = p.requests.iter().filter(|(_, at)| at.elapsed() > REQUEST_TIMEOUT).map(|(b, _)| *b).collect();
        if !stale.is_empty() {
            p.snubbed = true;
        }

        for b in &stale {
            p.requests.remove(b);
        }

        if let Some(pk) = st.picker.as_mut() {
            stale.iter().for_each(|b| pk.release(b));
        }

        self.interest = true;

        Ok(())
    }

    fn handle(&mut self, m: Message) -> Result<()> {
        match m {
            Message::Choke => self.choked(),
            Message::Unchoke => self.set(|p| p.peer_choking = false),
            Message::Interested => self.set(|p| p.peer_interested = true),
            Message::NotInterested => self.set(|p| p.peer_interested = false),
            Message::Have(i) => self.have(i),
            Message::Bitfield(bits) => self.bitfield(bits),
            Message::Request { index, begin, length } => self.request(Block { index, begin, length }),
            Message::Piece { index, begin, data } => self.piece(index, begin, data),
            Message::Cancel { index, begin, length } => {
                self.uploads.retain(|b| *b != Block { index, begin, length });
                Ok(())
            }
            Message::Port(port) => self.dht_port(port),
            Message::Extended { id, payload } => self.extended(id, &payload),
            Message::KeepAlive | Message::Unknown(_) => Ok(()),
        }
    }

    fn dht_port(&self, port: u16) -> Result<()> {
        if let Some(d) = &self.t.ctx.dht {
            d.add_node(SocketAddr::new(self.addr.ip(), port));
        }

        Ok(())
    }

    fn set(&mut self, f: impl FnOnce(&mut PeerState)) -> Result<()> {
        let mut st = self.t.lock();
        f(peer(&mut st, &self.addr)?);
        self.interest = true;

        Ok(())
    }

    fn choked(&mut self) -> Result<()> {
        let mut g = self.t.lock();
        let st = &mut *g;
        let p = peer(st, &self.addr)?;
        p.peer_choking = true;
        let dropped: Vec<Block> = p.requests.drain().map(|(b, _)| b).collect();
        if let Some(pk) = st.picker.as_mut() {
            dropped.iter().for_each(|b| pk.release(b));
        }

        Ok(())
    }

    fn have(&mut self, i: u32) -> Result<()> {
        let mut g = self.t.lock();
        let st = &mut *g;
        let p = peer(st, &self.addr)?;
        self.interest = true;
        let bits = match p.bits.as_mut() {
            Some(b) => b,
            None => {
                p.raw_have.push(i);
                return Ok(());
            }
        };
        if bits.get(i as usize) || i as usize >= bits.len() {
            return Ok(());
        }

        bits.set(i as usize, true);
        if let Some(pk) = st.picker.as_mut() {
            pk.peer_has(i as usize);
        }

        Ok(())
    }

    fn bitfield(&mut self, raw: Vec<u8>) -> Result<()> {
        let mut g = self.t.lock();
        let st = &mut *g;
        let n = st.meta.as_ref().map(|m| m.info.piece_count());
        let p = peer(st, &self.addr)?;
        self.interest = true;
        p.raw_bits = Some(raw);
        let n = match n {
            Some(n) => n,
            None => return Ok(()),
        };
        if let Some(old) = p.bits.take().filter(|b| b.count() > 0) {
            p.bits = Some(old);
            bail!("second bitfield");
        }

        let len_ok = p.raw_bits.as_ref().is_some_and(|b| b.len() == n.div_ceil(8));
        if !len_ok {
            bail!("bitfield has the wrong size");
        }

        convert_bits(p, n);
        let ones: Vec<usize> = p.bits.as_ref().map(|b| b.ones().collect()).unwrap_or_default();
        if let Some(pk) = st.picker.as_mut() {
            ones.into_iter().for_each(|i| pk.peer_has(i));
        }

        Ok(())
    }

    fn request(&mut self, b: Block) -> Result<()> {
        let st = self.t.lock();
        let choking = st.peers.get(&self.addr).is_none_or(|p| p.am_choking);
        let (pk, meta) = match (&st.picker, &st.meta) {
            (Some(pk), Some(m)) => (pk, m),
            _ => return Ok(()),
        };
        let fits = (b.index as usize) < meta.info.piece_count() && b.begin as u64 + b.length as u64 <= meta.info.piece_size(b.index as usize);
        let sane = b.length > 0 && b.length <= BLOCK * 8;
        if choking || !fits || !sane || !pk.have.get(b.index as usize) || self.uploads.len() >= 500 {
            return Ok(());
        }

        self.uploads.push_back(b);

        Ok(())
    }

    fn piece(&mut self, index: u32, begin: u32, data: Vec<u8>) -> Result<()> {
        let b = Block { index, begin, length: data.len() as u32 };
        let mut g = self.t.lock();
        let st = &mut *g;
        let p = peer(st, &self.addr)?;
        p.requests.remove(&b);
        p.down.add(b.length as u64);
        p.snubbed = false;
        st.down.add(b.length as u64);
        self.interest = true;
        let (pk, storage) = match (st.picker.as_mut(), st.storage.as_ref()) {
            (Some(pk), Some(s)) => (pk, s.clone()),
            _ => return Ok(()),
        };
        let res = match pk.needed(index as usize) {
            true => pk.received(&b),
            false => Received::Ignored,
        };
        if res == Received::Ignored {
            st.wasted += b.length as u64;
            return Ok(());
        }

        if let Err(e) = storage.write(index, begin, &data) {
            pk.lost(&b);
            drop(g);
            self.t.fail(format!("Could not write to disk: {e}"));

            return Err(e);
        }

        if res == Received::Complete {
            self.verify.push(index);
        }

        for other in st.peers.iter_mut().filter(|(a, _)| **a != self.addr).map(|(_, p)| p) {
            if other.requests.remove(&b).is_some() {
                let _ = other.tx.send(Cmd::Send(Message::Cancel { index, begin, length: b.length }));
            }
        }

        Ok(())
    }

    fn extended(&mut self, id: u8, payload: &[u8]) -> Result<()> {
        match id {
            ext::HANDSHAKE => self.ext_handshake(payload),
            ext::UT_METADATA => self.metadata(payload),
            ext::UT_PEX => self.pex(payload),
            _ => Ok(()),
        }
    }

    fn ext_handshake(&mut self, payload: &[u8]) -> Result<()> {
        let h = ExtHandshake::parse(payload)?;
        let client = h.client.clone().filter(|c| !c.trim().is_empty());

        self.set(|p| {
            p.client = client.unwrap_or_else(|| p.client.clone());
            p.ext = h;
        })
    }

    fn pex(&self, payload: &[u8]) -> Result<()> {
        if !self.t.private() {
            self.t.add_peers(&ext::parse_pex(payload));
        }

        Ok(())
    }

    fn metadata(&mut self, payload: &[u8]) -> Result<()> {
        let msg = ext::parse_metadata(payload)?;
        let t = self.t.clone();
        let mut g = t.lock();
        let st = &mut *g;
        let raw = st.meta.as_ref().map(|m| m.info.raw.clone());
        let p = st.peers.get_mut(&self.addr).ok_or_else(|| anyhow!("peer is gone"))?;
        self.interest = true;
        let reply_id = p.ext.metadata;
        let hash = self.t.info_hash;
        let fetches = &mut st.fetch;
        let mut fetch = p.meta_wait.and_then(|(_, size)| fetches.get_mut(&size));
        let done = match msg {
            MetaMsg::Request(piece) => {
                self.meta_reply(raw.as_deref(), reply_id, piece);
                None
            }
            MetaMsg::Reject(piece) => {
                fetch.iter_mut().for_each(|f| f.rejected(piece));
                None
            }
            MetaMsg::Data { piece, data } => fetch.and_then(|f| {
                f.got(piece, data);
                let raw = f.finish(&hash);
                if f.has(piece) {
                    p.meta_wait = None;
                }

                raw
            }),
        };
        drop(g);
        if let Some(raw) = done {
            t.metadata_ready(raw);
        }

        Ok(())
    }

    fn meta_reply(&mut self, raw: Option<&[u8]>, reply_id: Option<u8>, piece: u32) {
        let body = raw.and_then(|r| ext::metadata_data(r, piece)).unwrap_or_else(|| ext::metadata_reject(piece));
        if let Some(id) = reply_id {
            self.out.push(Message::Extended { id, payload: body });
        }
    }

    fn ask_metadata(&mut self, st: &mut State) -> Result<()> {
        let p = peer(st, &self.addr)?;
        let id = match p.ext.metadata {
            Some(id) => id,
            None => return Ok(()),
        };
        if p.meta_wait.is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(8)) {
            return Ok(());
        }

        let told = p.ext.metadata_size;
        let peers = &st.peers;
        let votes = |size: usize| peers.values().filter(|p| p.ext.metadata_size == Some(size)).count();
        let size = match told.or_else(|| st.fetch.keys().copied().max_by_key(|&s| votes(s))) {
            Some(size) => size,
            None => return Ok(()),
        };
        if !st.fetch.contains_key(&size) {
            st.fetch.retain(|&s, _| votes(s) > 0);
        }

        let next = st.fetch.entry(size).or_insert_with(|| ext::MetaFetch::new(size)).next_piece();
        if let Some(piece) = next {
            self.out.push(Message::Extended { id, payload: ext::metadata_request(piece) });
            peer(st, &self.addr)?.meta_wait = Some((Instant::now(), size));
        }

        Ok(())
    }

    fn fill(&mut self) -> Result<()> {
        let t = self.t.clone();
        let mut g = t.lock();
        let st = &mut *g;
        if st.meta.is_none() {
            return self.ask_metadata(st);
        }

        let p = st.peers.get_mut(&self.addr).ok_or_else(|| anyhow!("peer is gone"))?;
        let (pk, bits) = match (st.picker.as_mut(), p.bits.as_ref()) {
            (Some(pk), Some(bits)) => (pk, bits),
            _ => return Ok(()),
        };
        if self.interest {
            self.interest = false;
            let want = pk.interesting(bits);
            if want != p.am_interested {
                p.am_interested = want;
                self.out.push(if_msg(want));
            }
        }

        if !p.am_interested || p.peer_choking {
            return Ok(());
        }

        let reqq = p.ext.reqq.unwrap_or(250).clamp(16, 500);
        let depth = ((p.down.get() * 3 / BLOCK as u64) as usize).clamp(32, reqq);
        let need = depth.saturating_sub(p.requests.len());
        if need < 4 && !p.requests.is_empty() {
            return Ok(());
        }

        let mine: HashSet<Block> = p.requests.keys().copied().collect();
        let now = Instant::now();
        let mut picked = pk.pick(bits, need);
        if picked.is_empty() && p.requests.len() < 4 {
            picked = pk.endgame_pick(bits, &mine, 2);
        }

        for b in picked {
            p.requests.insert(b, now);
            self.out.push(Message::Request { index: b.index, begin: b.begin, length: b.length });
        }

        Ok(())
    }

    fn start_verify(&mut self) {
        for index in self.verify.drain(..) {
            let storage = match self.t.lock().storage.clone() {
                Some(s) => s,
                None => return,
            };
            let t = self.t.clone();
            tokio::task::spawn_blocking(move || {
                let ok = storage.verify(index);
                t.piece_done(index, ok);
            });
        }
    }

    async fn serve(&mut self, w: &mut Writer) -> Result<()> {
        for _ in 0..16 {
            let b = match self.uploads.pop_front() {
                Some(b) => b,
                None => return Ok(()),
            };
            let storage = self.t.lock().storage.clone().ok_or_else(|| anyhow!("no storage"))?;
            let data = storage.read(b.index, b.begin, b.length as usize)?;
            self.t.ctx.up.take(data.len()).await;
            let msg = Message::Piece { index: b.index, begin: b.begin, data };
            w.send(msg.to_bytes()).await?;
            let mut st = self.t.lock();
            st.up.add(b.length as u64);
            if let Some(p) = st.peers.get_mut(&self.addr) {
                p.up.add(b.length as u64);
            }
        }

        Ok(())
    }
}

fn if_msg(want: bool) -> Message {
    match want {
        true => Message::Interested,
        false => Message::NotInterested,
    }
}

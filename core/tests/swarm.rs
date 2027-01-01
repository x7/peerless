use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peerless_core::bencode::{self, Value};
use peerless_core::ext::{self, ExtHandshake, MetaMsg};
use peerless_core::magnet::Magnet;
use peerless_core::metainfo::{self, Metainfo};
use peerless_core::mse::Encryption;
use peerless_core::session::{Session, Settings, Source};
use peerless_core::torrent::Status;
use peerless_core::tracker::to_compact;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peerless-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    dir
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }

    out.truncate(len);

    out
}

async fn session(dir: &Path, up_limit: u64) -> Arc<Session> {
    session_with(dir, Settings { up_limit, ..Settings::default() }).await
}

async fn session_with(dir: &Path, base: Settings) -> Arc<Session> {
    let s = Settings { download_dir: dir.join("dl"), port: 0, dht: false, port_forward: false, ..base };
    std::fs::create_dir_all(dir.join("state")).unwrap();
    std::fs::write(dir.join("state/settings.json"), serde_json::to_vec(&s).unwrap()).unwrap();

    Session::start(dir.join("state")).await.unwrap()
}

fn query_bytes(q: &str, key: &str) -> Option<Vec<u8>> {
    let part = q.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}=")))?;

    Some(percent_encoding::percent_decode_str(part).collect())
}

async fn tracker() -> (String, Arc<Mutex<Vec<SocketAddr>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap());
    let peers: Arc<Mutex<Vec<SocketAddr>>> = Arc::default();
    let known = peers.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let q = req.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|(_, q)| q.to_string()).unwrap_or_default();
            let port: u16 = String::from_utf8(query_bytes(&q, "port").unwrap_or_default()).unwrap_or_default().parse().unwrap_or(0);
            let me: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
            let compact: Vec<u8> = {
                let mut list = known.lock().unwrap();
                if !list.contains(&me) {
                    list.push(me);
                }

                list.iter().filter(|a| **a != me).flat_map(to_compact).collect()
            };
            let body = bencode::dict(vec![("interval", Value::Int(60)), ("peers", Value::Bytes(compact))]).encode();
            let head = format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = sock.write_all(&[head.as_bytes(), &body].concat()).await;
        }
    });

    (url, peers)
}

async fn counted_proxy(port: u16) -> (SocketAddr, Arc<AtomicUsize>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dials: Arc<AtomicUsize> = Arc::default();
    let count = dials.clone();
    let task = tokio::spawn(async move {
        let mut links = JoinSet::new();
        loop {
            let (mut near, _) = listener.accept().await.unwrap();
            count.fetch_add(1, Ordering::Relaxed);
            links.spawn(async move {
                let mut far = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
            });
        }
    });

    (addr, dials, task)
}

async fn wait_for(s: &Session, id: u64, what: &str, done: impl Fn(&peerless_core::view::View) -> bool) {
    let start = Instant::now();
    loop {
        let v = s.views().into_iter().find(|v| v.id == id).unwrap();
        if done(&v) {
            return;
        }

        assert!(start.elapsed() < Duration::from_secs(90), "timed out waiting for {what}: {:?} {:.1}% peers={} err={:?}", v.status, v.progress * 100.0, v.peers, v.error);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn same_tree(a: &Path, b: &Path) {
    for entry in std::fs::read_dir(a).unwrap() {
        let p = entry.unwrap().path();
        let other = b.join(p.file_name().unwrap());
        if p.is_dir() {
            same_tree(&p, &other);
            continue;
        }

        assert!(std::fs::read(&p).unwrap() == std::fs::read(&other).unwrap(), "{} differs", other.display());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeder_leecher_and_magnet() {
    let root = scratch("swarm");
    let src = root.join("seed/dl/album");
    std::fs::create_dir_all(src.join("extras")).unwrap();
    std::fs::write(src.join("track one.flac"), noise(3_000_123, 1)).unwrap();
    std::fs::write(src.join("extras/cover.png"), noise(70_001, 2)).unwrap();
    std::fs::write(src.join("extras/empty.txt"), b"").unwrap();
    std::fs::write(src.join("notes.txt"), noise(999, 3)).unwrap();

    let (url, _) = tracker().await;
    let meta = metainfo::create(&src, 64 * 1024, vec![url.clone()]).unwrap();
    let bytes = meta.to_bytes();
    assert_eq!(Metainfo::parse(&bytes).unwrap().info_hash, meta.info_hash);

    let seed = session(&root.join("seed"), 0).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&leech, lid, "leecher download", |v| v.status == Status::Seeding).await;
    same_tree(&src, &root.join("leech/dl/album"));
    assert!(leech.add(Source::File(bytes.clone()), None, false).is_err());

    let peer = format!("127.0.0.1:{}", seed.port());
    let magnet = Magnet { info_hash: meta.info_hash, name: None, trackers: vec![], peers: vec![peer] };
    let mag = session(&root.join("magnet"), 0).await;
    let mid = mag.add(Source::Magnet(magnet.to_uri() + &format!("&x.pe=127.0.0.1:{}", seed.port())), None, false).unwrap();
    wait_for(&mag, mid, "magnet download", |v| v.status == Status::Seeding).await;
    same_tree(&src, &root.join("magnet/dl/album"));
    assert_eq!(mag.views()[0].name, "album");

    let d = mag.detail(mid).unwrap();
    assert_eq!(d.files.len(), 4);
    assert!(d.files.iter().all(|f| f.done == f.size));

    for s in [&seed, &leech, &mag] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_restart() {
    let root = scratch("resume");
    let src = root.join("seed/dl/big.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(6_000_000, 9)).unwrap();
    let (url, _) = tracker().await;
    let bytes = metainfo::create(&src, 256 * 1024, vec![url]).unwrap().to_bytes();

    let seed = session(&root.join("seed"), 1500).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&leech, lid, "partial download", |v| v.progress > 0.3).await;
    leech.shutdown().await;
    let before = leech.views()[0].done;
    drop(leech);

    let again = session(&root.join("leech"), 0).await;
    let v = again.views()[0].clone();
    assert!(v.done >= before, "lost progress over restart: {} < {before}", v.done);
    seed.set_settings(Settings { up_limit: 0, ..seed.settings() });
    wait_for(&again, v.id, "resumed download", |v| v.status == Status::Seeding).await;
    assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(root.join("leech/dl/big.bin")).unwrap());
    seed.shutdown().await;
    again.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encryption_policies() {
    let root = scratch("crypto");
    let src = root.join("seed/dl/data.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(4_000_000, 5)).unwrap();
    let (url, _) = tracker().await;
    let bytes = metainfo::create(&src, 256 * 1024, vec![url]).unwrap().to_bytes();

    let seed = session_with(&root.join("seed"), Settings { encryption: Encryption::Require, up_limit: 1000, ..Settings::default() }).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let plain = session_with(&root.join("plain"), Settings { encryption: Encryption::Off, ..Settings::default() }).await;
    let pid = plain.add(Source::File(bytes.clone()), None, false).unwrap();
    plain.add_peer(pid, format!("127.0.0.1:{}", seed.port()).parse().unwrap());
    tokio::time::sleep(Duration::from_secs(4)).await;
    let v = plain.views()[0].clone();
    assert!(v.done == 0 && v.peers == 0, "a plain-only client got through to a seeder that requires encryption");
    plain.shutdown().await;

    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&leech, lid, "first pieces", |v| v.progress > 0.1).await;
    let peers = leech.detail(lid).unwrap().peers;
    assert!(!peers.is_empty() && peers.iter().all(|p| p.encrypted), "seeder link should be encrypted");
    wait_for(&leech, lid, "encrypted download", |v| v.status == Status::Seeding).await;
    assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(root.join("leech/dl/data.bin")).unwrap());
    for s in [&seed, &leech] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recheck_keeps_paused() {
    let root = scratch("recheck");
    let src = root.join("s/dl/data.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(2_000_000, 7)).unwrap();
    let bytes = metainfo::create(&src, 256 * 1024, vec![]).unwrap().to_bytes();

    let s = session(&root.join("s"), 0).await;
    let id = s.add(Source::File(bytes), None, true).unwrap();
    s.recheck(id);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let v = s.views()[0].clone();
    assert_eq!(v.status, Status::Paused, "recheck of a paused torrent left it {:?}", v.status);
    assert_eq!(v.progress, 1.0);
    s.resume(id);
    wait_for(&s, id, "seeding after resume", |v| v.status == Status::Seeding).await;
    s.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn added_without_starting_stays_paused_after_restart() {
    let root = scratch("add-paused");
    let magnet = Magnet { info_hash: [7; 20], name: Some("later".into()), trackers: vec![], peers: vec![] };
    let s = session(&root.join("s"), 0).await;
    s.add(Source::Magnet(magnet.to_uri()), None, true).unwrap();
    assert_eq!(s.views()[0].status, Status::Paused);
    s.shutdown().await;
    drop(s);

    let again = session(&root.join("s"), 0).await;
    let v = again.views()[0].clone();
    assert_eq!(v.status, Status::Paused, "a torrent added without starting started by itself after a restart");
    again.resume(v.id);
    assert_eq!(again.views()[0].status, Status::Metadata);
    again.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recheck_of_a_paused_magnet_does_nothing() {
    let root = scratch("recheck-magnet");
    let magnet = Magnet { info_hash: [7; 20], name: Some("later".into()), trackers: vec![], peers: vec![] };
    let s = session(&root.join("s"), 0).await;
    let id = s.add(Source::Magnet(magnet.to_uri()), None, true).unwrap();
    s.recheck(id);
    assert_eq!(s.views()[0].status, Status::Paused);
    s.resume(id);
    assert_eq!(s.views()[0].status, Status::Metadata);
    s.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reselecting_a_file_after_done_reconnects() {
    let root = scratch("reselect");
    let src = root.join("seed/dl/pack");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.bin"), noise(1_000_000, 11)).unwrap();
    std::fs::write(src.join("b.bin"), noise(1_000_000, 12)).unwrap();
    let (url, _) = tracker().await;
    let bytes = metainfo::create(&src, 64 * 1024, vec![url]).unwrap().to_bytes();

    let seed = session(&root.join("seed"), 0).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes.clone()), None, true).unwrap();
    leech.set_wanted(lid, 1, false);
    leech.resume(lid);
    wait_for(&leech, lid, "first file", |v| v.status == Status::Seeding).await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    leech.set_wanted(lid, 1, true);
    let start = Instant::now();
    wait_for(&leech, lid, "second file", |v| v.status == Status::Seeding && v.done == v.size).await;
    assert!(start.elapsed() < Duration::from_secs(30), "took {:?} to pick the seeder back up", start.elapsed());
    same_tree(&src, &root.join("leech/dl/pack"));
    for s in [&seed, &leech] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn complete_torrent_tells_tracker_nothing_is_left() {
    let root = scratch("announce-left");
    let src = root.join("seed/dl/done.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(8_000_000, 21)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let q = req.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|(_, q)| q.to_string()).unwrap_or_default();
            let text = |k: &str| String::from_utf8(query_bytes(&q, k).unwrap_or_default()).unwrap_or_default();
            log.lock().unwrap().push((text("event"), text("left")));
            let body = bencode::dict(vec![("interval", Value::Int(60)), ("peers", Value::Bytes(vec![]))]).encode();
            let head = format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = sock.write_all(&[head.as_bytes(), &body].concat()).await;
        }
    });

    let bytes = metainfo::create(&src, 16 * 1024, vec![url]).unwrap().to_bytes();
    let s = session(&root.join("seed"), 0).await;
    let id = s.add(Source::File(bytes), None, false).unwrap();
    wait_for(&s, id, "seeder check", |v| v.status == Status::Seeding).await;
    let start = Instant::now();
    while seen.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no announce reached the tracker");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let first = seen.lock().unwrap()[0].clone();
    assert_eq!(first, ("started".to_string(), "0".to_string()), "first announce of a complete torrent");
    s.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn piece_is_fetched_again_after_a_disk_error() {
    let root = scratch("disk-error");
    let src = root.join("seed/dl/pack");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.bin"), noise(16 * 1024, 31)).unwrap();
    std::fs::write(src.join("b.bin"), noise(16 * 1024, 32)).unwrap();
    let bytes = metainfo::create(&src, 32 * 1024, vec![]).unwrap().to_bytes();

    let seed = session(&root.join("seed"), 0).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let blocked = root.join("leech/dl/pack/b.bin");
    std::fs::create_dir_all(&blocked).unwrap();
    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes), None, false).unwrap();
    leech.add_peer(lid, format!("127.0.0.1:{}", seed.port()).parse().unwrap());
    wait_for(&leech, lid, "disk error", |v| v.status == Status::Error).await;

    std::fs::remove_dir(&blocked).unwrap();
    leech.resume(lid);
    wait_for(&leech, lid, "resume", |v| v.status == Status::Downloading).await;
    seed.add_peer(sid, format!("127.0.0.1:{}", leech.port()).parse().unwrap());
    wait_for(&leech, lid, "the rest of the piece", |v| v.status == Status::Seeding).await;
    same_tree(&src, &root.join("leech/dl/pack"));
    for s in [&seed, &leech] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resuming_reconnects_right_away() {
    let root = scratch("reconnect");
    let src = root.join("seed/dl/data.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(8_000_000, 41)).unwrap();
    let bytes = metainfo::create(&src, 64 * 1024, vec![]).unwrap().to_bytes();

    let seed = session(&root.join("seed"), 100).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes), None, false).unwrap();
    leech.add_peer(lid, format!("127.0.0.1:{}", seed.port()).parse().unwrap());
    wait_for(&leech, lid, "first connection", |v| v.peers == 1).await;

    for gap in [Duration::from_secs(2), Duration::ZERO] {
        leech.pause(lid);
        tokio::time::sleep(gap).await;
        leech.resume(lid);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let start = Instant::now();
        wait_for(&leech, lid, "the seeder after resuming", |v| v.peers == 1).await;
        assert!(start.elapsed() < Duration::from_secs(15), "took {:?} to get the seeder back after a {gap:?} pause", start.elapsed());
    }

    for s in [&seed, &leech] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connected_peers_and_ourselves_are_not_dialed_again() {
    let root = scratch("redial");
    let src = root.join("seed/dl/data.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(8_000_000, 51)).unwrap();
    let bytes = metainfo::create(&src, 64 * 1024, vec![]).unwrap().to_bytes();

    let seed = session(&root.join("seed"), 100).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;
    let leech = session(&root.join("leech"), 0).await;
    let lid = leech.add(Source::File(bytes), None, false).unwrap();

    let (inbound, _, inbound_task) = counted_proxy(leech.port()).await;
    seed.add_peer(sid, inbound);
    wait_for(&leech, lid, "the seeder to connect", |v| v.peers == 1).await;

    let (to_seed, seed_dials, _) = counted_proxy(seed.port()).await;
    let (to_self, self_dials, _) = counted_proxy(leech.port()).await;
    leech.add_peer(lid, to_seed);
    leech.add_peer(lid, to_self);
    tokio::time::sleep(Duration::from_secs(6)).await;
    let dials = (seed_dials.load(Ordering::Relaxed), self_dials.load(Ordering::Relaxed));
    assert_eq!(dials, (1, 1), "dials to a connected peer and to ourselves in 6 seconds");

    inbound_task.abort();
    let start = Instant::now();
    while seed_dials.load(Ordering::Relaxed) < 2 {
        assert!(start.elapsed() < Duration::from_secs(10), "the seeder was not dialed after its own connection dropped");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    wait_for(&leech, lid, "the seeder to come back", |v| v.peers == 1).await;
    assert_eq!(self_dials.load(Ordering::Relaxed), 1);
    for s in [&seed, &leech] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trackers_from_a_second_add_are_used_right_away() {
    let root = scratch("more-trackers");
    let src = root.join("seed/dl/data.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(500_000, 61)).unwrap();
    let ((from_file, file_seen), (from_magnet, magnet_seen), (while_paused, paused_seen)) = (tracker().await, tracker().await, tracker().await);
    let file = |urls: Vec<String>| Source::File(metainfo::create(&src, 64 * 1024, urls).unwrap().to_bytes());
    let magnet = |url: &String| {
        let info_hash = metainfo::create(&src, 64 * 1024, vec![]).unwrap().info_hash;
        Source::Magnet(Magnet { info_hash, name: None, trackers: vec![url.clone(), url.clone()], peers: vec![] }.to_uri())
    };
    let contacted = async |seen: &Mutex<Vec<SocketAddr>>, port: u16, what: &str| {
        let start = Instant::now();
        while !seen.lock().unwrap().iter().any(|a| a.port() == port) {
            assert!(start.elapsed() < Duration::from_secs(10), "the tracker added {what} was never contacted");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };

    let seed = session(&root.join("seed"), 0).await;
    seed.add(file(vec![from_file.clone()]), None, false).unwrap();
    contacted(&file_seen, seed.port(), "with the torrent").await;

    let leech = session(&root.join("leech"), 0).await;
    let id = leech.add(file(vec![]), None, false).unwrap();
    wait_for(&leech, id, "leecher check", |v| v.status == Status::Downloading).await;
    assert!(leech.add(file(vec![from_file]), None, false).is_err());
    contacted(&file_seen, leech.port(), "from a file").await;
    wait_for(&leech, id, "the download", |v| v.status == Status::Seeding).await;

    assert!(leech.add(magnet(&from_magnet), None, false).is_err());
    contacted(&magnet_seen, leech.port(), "from a magnet").await;
    assert_eq!(leech.detail(id).unwrap().trackers.len(), 2);

    leech.pause(id);
    assert!(leech.add(magnet(&while_paused), None, false).is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(paused_seen.lock().unwrap().is_empty(), "a paused torrent contacted a tracker");
    leech.resume(id);
    contacted(&paused_seen, leech.port(), "while paused").await;

    for s in [&seed, &leech] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn torrent_file_fills_in_a_waiting_magnet() {
    let root = scratch("magnet-file");
    let src = root.join("seed/dl/data.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, noise(1_000_000, 11)).unwrap();
    let (url, _) = tracker().await;
    let meta = metainfo::create(&src, 64 * 1024, vec![url]).unwrap();
    let bytes = meta.to_bytes();
    let magnet = Magnet { info_hash: meta.info_hash, name: Some("link".into()), trackers: vec![], peers: vec![] }.to_uri();

    let seed = session(&root.join("seed"), 0).await;
    let sid = seed.add(Source::File(bytes.clone()), None, false).unwrap();
    wait_for(&seed, sid, "seeder check", |v| v.status == Status::Seeding).await;

    let mut runs = JoinSet::new();
    for (dir, magnet_paused, file_paused) in [("on-on", false, false), ("off-on", true, false), ("on-off", false, true), ("off-off", true, true)] {
        let (root, src, bytes, magnet) = (root.join(dir), src.clone(), bytes.clone(), magnet.clone());
        runs.spawn(async move {
            let s = session(&root, 0).await;
            let id = s.add(Source::Magnet(magnet), None, magnet_paused).unwrap();
            let picked = root.join("picked");
            let same = s.add(Source::File(bytes.clone()), Some(picked.clone()), file_paused).unwrap();
            assert_eq!((same, s.views().len()), (id, 1), "{dir}");
            assert_eq!(s.views()[0].name, "data.bin", "{dir}");
            assert_eq!(s.detail(id).unwrap().files.len(), 1, "{dir}");
            if file_paused {
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert_eq!(s.views()[0].status, Status::Paused, "{dir}");
                s.resume(id);
            }

            wait_for(&s, id, "download with the file", |v| v.status == Status::Seeding).await;
            assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(picked.join("data.bin")).unwrap(), "{dir}");
            assert!(s.add(Source::File(bytes), None, false).is_err(), "{dir}");
            s.shutdown().await;
        });
    }

    while let Some(r) = runs.join_next().await {
        r.unwrap();
    }

    seed.shutdown().await;
}

#[derive(Clone, Copy, Debug)]
enum Answer {
    Info,
    Junk,
    Refusal,
}

async fn info_peer(port: u16, meta: Metainfo, size: Option<usize>, answer: Answer) {
    let framed = |id: u8, body: Vec<u8>| [&(body.len() as u32 + 2).to_be_bytes()[..], &[20, id], &body].concat();
    let junk = vec![7u8; size.unwrap_or(0)];
    let mut sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let id = format!("-XX0001-{:012}", sock.local_addr().unwrap().port());
    let hello = [&b"\x13BitTorrent protocol\0\0\0\0\0\x10\0\0"[..], &meta.info_hash, id.as_bytes()].concat();
    sock.write_all(&hello).await.unwrap();
    sock.write_all(&framed(ext::HANDSHAKE, ExtHandshake::ours(size, 1))).await.unwrap();
    sock.read_exact(&mut [0u8; 68]).await.unwrap();
    while let Ok(len) = sock.read_u32().await {
        let mut msg = vec![0u8; len as usize];
        if sock.read_exact(&mut msg).await.is_err() {
            return;
        }

        let piece = match msg.strip_prefix(&[20, ext::UT_METADATA]).map(ext::parse_metadata) {
            Some(Ok(MetaMsg::Request(piece))) => piece,
            _ => continue,
        };
        let body = match answer {
            Answer::Info => ext::metadata_data(&meta.info.raw, piece),
            Answer::Junk => ext::metadata_data(&junk, piece),
            Answer::Refusal => None,
        };
        let _ = sock.write_all(&framed(ext::UT_METADATA, body.unwrap_or_else(|| ext::metadata_reject(piece)))).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_bad_peer_does_not_hold_up_a_magnet() {
    let root = scratch("magnet-bad-peer");
    let src = root.join("data.bin");
    std::fs::write(&src, noise(2_500_000, 12)).unwrap();
    let meta = metainfo::create(&src, 1024, vec![]).unwrap();
    let real = meta.info.raw.len();
    assert!(real > 2 * ext::METADATA_PIECE);
    let magnet = Magnet { info_hash: meta.info_hash, name: None, trackers: vec![], peers: vec![] }.to_uri();

    let mut runs = JoinSet::new();
    let cases = [
        ("wrong-size", Some(real + 20_000), Answer::Junk, Some(real)),
        ("tiny-size", Some(10), Answer::Refusal, Some(real)),
        ("refuses", Some(real), Answer::Refusal, Some(real)),
        ("junk", Some(real), Answer::Junk, Some(real)),
        ("good-one-gave-no-size", Some(real), Answer::Refusal, None),
    ];
    for (dir, bad_size, bad, good_size) in cases {
        let (root, meta, magnet) = (root.join(dir), meta.clone(), magnet.clone());
        runs.spawn(async move {
            let s = session(&root, 0).await;
            let id = s.add(Source::Magnet(magnet), None, false).unwrap();
            let bad = tokio::spawn(info_peer(s.port(), meta.clone(), bad_size, bad));
            tokio::time::sleep(Duration::from_secs(1)).await;
            let good = tokio::spawn(info_peer(s.port(), meta, good_size, Answer::Info));
            wait_for(&s, id, dir, |v| v.name == "data.bin").await;
            bad.abort();
            good.abort();
            s.shutdown().await;
        });
    }

    while let Some(r) = runs.join_next().await {
        r.unwrap();
    }
}

use std::path::PathBuf;
use std::time::{Duration, Instant};

use peerless_core::mse::Encryption;
use peerless_core::session::{Session, Settings, Source};
use peerless_core::torrent::Status;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: fetch <file.torrent|magnet> <dir> [--no-dht] [--seconds N] [--encryption prefer|require|off] [--port N] [--peer ip:port] [--stay]");
        std::process::exit(2);
    }

    let dir = PathBuf::from(&args[2]);
    let dht = !args.iter().any(|a| a == "--no-dht");
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let limit: u64 = opt("--seconds").and_then(|s| s.parse().ok()).unwrap_or(1800);
    let port: u16 = opt("--port").and_then(|s| s.parse().ok()).unwrap_or(0);
    let encryption = match opt("--encryption").as_deref() {
        Some("require") => Encryption::Require,
        Some("off") => Encryption::Off,
        _ => Encryption::Prefer,
    };
    let stay = args.iter().any(|a| a == "--stay");
    std::fs::create_dir_all(dir.join("state"))?;
    let s = Settings { download_dir: dir.join("dl"), port, dht, encryption, port_forward: false, ..Settings::default() };
    std::fs::write(dir.join("state/settings.json"), serde_json::to_vec(&s)?)?;
    let session = Session::start(dir.join("state")).await?;
    let src = match args[1].starts_with("magnet:") {
        true => Source::Magnet(args[1].clone()),
        false => Source::File(std::fs::read(&args[1])?),
    };
    let id = session.add(src, None, false)?;
    if let Some(peer) = opt("--peer") {
        session.add_peer(id, peer.parse()?);
    }

    let start = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let v = session.views().into_iter().find(|v| v.id == id).unwrap();
        let t = session.totals();
        let d = session.detail(id).unwrap();
        let clients: Vec<String> = d.peers.iter().take(4).map(|p| p.client.clone()).collect();
        let enc = d.peers.iter().filter(|p| p.encrypted).count();
        let trackers: Vec<String> = d.trackers.iter().map(|t| format!("{}={}", t.url.split('/').nth(2).unwrap_or(""), t.status)).collect();
        println!(
            "{:>5}s {:?} {:.1}% wasted={} {} KiB/s down {} KiB/s up peers={} encrypted={} known={} dht={:?} meta={:?} fails={} trackers={:?} clients={:?}",
            start.elapsed().as_secs(),
            v.status,
            v.progress * 100.0,
            v.wasted,
            v.down / 1024,
            v.up / 1024,
            v.peers,
            enc,
            v.known,
            t.dht_nodes,
            v.meta_parts,
            v.hash_fails,
            trackers,
            clients
        );
        let done = v.status == Status::Seeding && !stay;
        if done || start.elapsed().as_secs() > limit {
            break;
        }
    }

    session.shutdown().await;

    Ok(())
}

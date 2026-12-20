use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

#[cfg(unix)]
mod link {
    use std::io::Result;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};

    fn socket(dir: &Path) -> PathBuf {
        dir.join("peerless.sock")
    }

    pub fn connect(dir: &Path) -> Option<UnixStream> {
        UnixStream::connect(socket(dir)).ok()
    }

    pub fn accept(dir: &Path) -> Result<impl Iterator<Item = UnixStream> + Send + use<>> {
        let path = socket(dir);
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;

        Ok(std::iter::from_fn(move || listener.accept().ok()).map(|(s, _)| s))
    }

    pub fn cleanup(dir: &Path) {
        let _ = std::fs::remove_file(socket(dir));
    }
}

#[cfg(windows)]
mod link {
    use std::io::{Read, Result, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const KEY: usize = 32;
    const HELLO: &[u8; 8] = b"peerless";
    const WAIT: Duration = Duration::from_secs(1);

    fn note(dir: &Path) -> PathBuf {
        dir.join("peerless.port")
    }

    fn greet(mut s: TcpStream, key: &[u8]) -> Option<TcpStream> {
        s.set_read_timeout(Some(WAIT)).ok()?;
        s.write_all(key).ok()?;
        let mut hello = [0; HELLO.len()];
        s.read_exact(&mut hello).ok()?;

        (&hello == HELLO).then_some(s)
    }

    fn admit(mut s: TcpStream, key: &[u8]) -> Option<TcpStream> {
        s.set_read_timeout(Some(WAIT)).ok()?;
        let mut sent = [0; KEY];
        s.read_exact(&mut sent).ok()?;
        if sent != key {
            return None;
        }

        s.write_all(HELLO).ok()?;

        Some(s)
    }

    pub fn connect(dir: &Path) -> Option<TcpStream> {
        let text = std::fs::read_to_string(note(dir)).ok()?;
        let (port, key) = text.split_once(' ')?;
        let addr = (Ipv4Addr::LOCALHOST, port.parse().ok()?).into();

        greet(TcpStream::connect_timeout(&addr, WAIT).ok()?, key.as_bytes())
    }

    pub fn accept(dir: &Path) -> Result<impl Iterator<Item = TcpStream> + Send + use<>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let key = format!("{:032x}", rand::random::<u128>());
        std::fs::write(note(dir), format!("{} {key}", listener.local_addr()?.port()))?;

        Ok(std::iter::from_fn(move || listener.accept().ok()).filter_map(move |(s, _)| admit(s, key.as_bytes())))
    }

    pub fn cleanup(dir: &Path) {
        let _ = std::fs::remove_file(note(dir));
    }
}

pub fn normalize(arg: &str) -> String {
    if arg.starts_with("magnet:") {
        return arg.to_string();
    }

    let path = match arg.starts_with("file:") {
        true => url::Url::parse(arg).ok().and_then(|u| u.to_file_path().ok()).unwrap_or_else(|| PathBuf::from(arg)),
        false => PathBuf::from(arg),
    };

    std::fs::canonicalize(&path).unwrap_or(path).to_string_lossy().into_owned()
}

pub fn forward(dir: &Path, items: &[String]) -> bool {
    let mut stream = match link::connect(dir) {
        Some(s) => s,
        None => return false,
    };
    let mut msg = items.join("\n");
    msg.push_str("\n\n");

    stream.write_all(msg.as_bytes()).is_ok()
}

pub fn listen(dir: &Path, tx: Sender<String>, ctx: Arc<OnceLock<egui::Context>>) {
    let incoming = match link::accept(dir) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("peerless: single-instance socket unavailable: {e}");
            return;
        }
    };
    std::thread::spawn(move || {
        for stream in incoming {
            for line in BufReader::new(stream).lines().map_while(Result::ok).filter(|l| !l.is_empty()) {
                let _ = tx.send(line);
            }

            if let Some(c) = ctx.get() {
                c.send_viewport_cmd(egui::ViewportCommand::Focus);
                c.request_repaint();
            }
        }
    });
}

pub fn cleanup(dir: &Path) {
    link::cleanup(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_items_to_the_open_window() {
        let dir = std::env::temp_dir().join(format!("peerless-ipc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let items = vec!["magnet:?xt=one".to_string(), "two".to_string()];
        assert!(!forward(&dir, &items));

        let (tx, rx) = std::sync::mpsc::channel();
        listen(&dir, tx, Arc::default());
        assert!(forward(&dir, &items));
        let wait = std::time::Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(wait).unwrap(), items[0]);
        assert_eq!(rx.recv_timeout(wait).unwrap(), items[1]);
        cleanup(&dir);
        assert!(!forward(&dir, &items));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opens_file_links_from_the_file_manager() {
        let dir = std::env::temp_dir().join(format!("peerless-uri-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Big Buck Bunny é.torrent");
        std::fs::write(&file, b"d4:infode").unwrap();
        let real = std::fs::canonicalize(&file).unwrap().to_string_lossy().into_owned();
        let uri = url::Url::from_file_path(&file).unwrap().to_string();
        assert!(uri.contains("%20"));
        assert_eq!(normalize(&uri), real);
        assert_eq!(normalize(file.to_str().unwrap()), real);
        assert_eq!(normalize("magnet:?xt=urn:btih:abc"), "magnet:?xt=urn:btih:abc");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

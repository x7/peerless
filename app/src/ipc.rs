use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

fn socket(dir: &Path) -> PathBuf {
    dir.join("peerless.sock")
}

pub fn normalize(arg: &str) -> String {
    if arg.starts_with("magnet:") {
        return arg.to_string();
    }

    let path = arg.strip_prefix("file://").unwrap_or(arg);

    std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string())
}

pub fn forward(dir: &Path, items: &[String]) -> bool {
    let mut stream = match UnixStream::connect(socket(dir)) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let mut msg = items.join("\n");
    msg.push_str("\n\n");

    stream.write_all(msg.as_bytes()).is_ok()
}

pub fn listen(dir: &Path, tx: Sender<String>, ctx: Arc<OnceLock<egui::Context>>) {
    let path = socket(dir);
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("peerless: single-instance socket unavailable: {e}");
            return;
        }
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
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
    let _ = std::fs::remove_file(socket(dir));
}

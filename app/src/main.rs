#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod detail;
mod dialogs;
mod ipc;
mod list;
mod theme;
mod widgets;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use peerless_core::session::{Session, default_dir};

const ICON: usize = 64;

fn square(rgba: &mut [u8], x0: usize, y0: usize, color: [u8; 4]) {
    for idx in (0..16 * 16).map(|i| ((y0 + i / 16) * ICON + x0 + i % 16) * 4) {
        rgba[idx..idx + 4].copy_from_slice(&color);
    }
}

fn window_icon() -> egui::IconData {
    let mut rgba = vec![0u8; ICON * ICON * 4];
    let filled = [true, true, true, true, false, true, false, true, false];
    for (i, on) in filled.iter().enumerate() {
        let color: [u8; 4] = match on {
            true => [47, 107, 214, 255],
            false => [200, 198, 190, 255],
        };
        square(&mut rgba, 6 + (i % 3) * 18, 6 + (i / 3) * 18, color);
    }

    egui::IconData { rgba, width: ICON as u32, height: ICON as u32 }
}

#[cfg(unix)]
async fn asked_to_quit() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[cfg(windows)]
async fn asked_to_quit() {
    let _ = tokio::signal::ctrl_c().await;
}

fn main() -> eframe::Result {
    let dir = std::env::var_os("PEERLESS_HOME").map(PathBuf::from).unwrap_or_else(default_dir);
    let items: Vec<String> = std::env::args().skip(1).map(|a| ipc::normalize(&a)).collect();
    if ipc::forward(&dir, &items) {
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(4).thread_name("peerless").build().expect("tokio runtime");
    let session = match rt.block_on(Session::start(dir.clone())) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("peerless: could not start: {e:#}");
            std::process::exit(1);
        }
    };

    let quit = session.clone();
    let quit_dir = dir.clone();
    rt.spawn(async move {
        asked_to_quit().await;
        quit.shutdown().await;
        ipc::cleanup(&quit_dir);
        std::process::exit(0);
    });

    let (tx, rx) = std::sync::mpsc::channel();
    let ctx_slot: Arc<OnceLock<egui::Context>> = Arc::default();
    ipc::listen(&dir, tx.clone(), ctx_slot.clone());
    for item in items {
        let _ = tx.send(item);
    }

    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Peerless")
            .with_app_id("peerless")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([720.0, 440.0])
            .with_icon(window_icon()),
        ..Default::default()
    };
    let s = session.clone();
    let res = eframe::run_native(
        "Peerless",
        opts,
        Box::new(move |cc| {
            let _ = ctx_slot.set(cc.egui_ctx.clone());
            Ok(Box::new(app::App::new(cc, s, rx, tx)))
        }),
    );

    rt.block_on(session.shutdown());
    ipc::cleanup(&dir);

    res
}

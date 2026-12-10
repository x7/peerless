use egui::{Align2, Color32, Rect, Sense, Stroke, Ui, pos2, vec2};
use peerless_core::torrent::Status;
use peerless_core::view::{Detail, PieceState, View};

use crate::app::{App, Cmd, Tab};
use crate::theme::{Face, MONO, SMALL, Theme, UI};
use crate::widgets::{self, Icon, galley, paint};

const HEAD: f32 = 38.0;
const ROW: f32 = 28.0;

struct Col {
    title: &'static str,
    w: f32,
    right: bool,
}

fn col(title: &'static str, w: f32, right: bool) -> Col {
    Col { title, w, right }
}

fn spans(cols: &[Col], left: f32, total: f32) -> Vec<(f32, f32)> {
    let fixed: f32 = cols.iter().map(|c| c.w).sum();
    let flex = (total - fixed).max(120.0);
    let mut x = left;
    let mut out = Vec::new();
    for c in cols {
        let w = match c.w {
            0.0 => flex,
            w => w,
        };
        out.push((x, w));
        x += w;
    }

    out
}

fn cell(ui: &Ui, rect: Rect, text: &str, right: bool, color: Color32, face: Face) {
    let size = match face {
        Face::Ui => SMALL + 0.5,
        _ => MONO,
    };
    let g = widgets::clipped(ui, text, size, 400.0, color, face, rect.width() - 14.0);
    let (pos, align) = match right {
        true => (pos2(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER),
        false => (pos2(rect.left() + 2.0, rect.center().y), Align2::LEFT_CENTER),
    };
    paint(ui.painter(), pos, align, g);
}

fn table(ui: &mut Ui, th: &Theme, cols: &[Col], rows: usize, mut draw: impl FnMut(&mut Ui, usize, &[Rect])) {
    let full = ui.max_rect();
    let left = full.left() + 18.0;
    let total = full.width() - 30.0;
    let xs = spans(cols, left, total);
    let head = Rect::from_min_size(full.min, vec2(full.width(), 26.0));
    for (c, (x, w)) in cols.iter().zip(&xs) {
        cell(ui, Rect::from_min_size(pos2(*x, head.top()), vec2(*w, 26.0)), c.title, c.right, th.faint, Face::Ui);
    }

    ui.painter().line_segment([pos2(full.left(), head.bottom() - 0.5), pos2(full.right(), head.bottom() - 0.5)], Stroke::new(1.0, th.line));
    ui.advance_cursor_after_rect(head);
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::vertical().id_salt(cols[0].title).auto_shrink([false, false]).show_rows(ui, ROW, rows, |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for i in range {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            if i % 2 == 1 {
                ui.painter().rect_filled(rect, 0.0, th.hover.gamma_multiply(0.6));
            }

            let rects: Vec<Rect> = xs.iter().map(|(x, w)| Rect::from_min_size(pos2(*x, rect.top()), vec2(*w, ROW))).collect();
            draw(ui, i, &rects);
        }
    });
}

fn files(app: &App, ui: &mut Ui, v: &View, d: &Detail, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    let cols = [col("", 30.0, false), col("Name", 0.0, false), col("Size", 100.0, true), col("Progress", 170.0, false)];
    table(ui, &th, &cols, d.files.len(), |ui, i, r| {
        let f = &d.files[i];
        let mut on = f.wanted;
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(r[0]).layout(egui::Layout::left_to_right(egui::Align::Center)));
        if widgets::check(&mut slot, &th, &mut on, "").changed() {
            cmds.push(Cmd::SetWanted(v.id, i, on));
        }

        let color = match f.wanted {
            true => th.text,
            false => th.faint,
        };
        cell(ui, r[1], &f.path, false, color, Face::Ui);
        cell(ui, r[2], &widgets::bytes(f.size), true, th.dim, Face::Mono);
        let frac = f.done as f32 / f.size.max(1) as f32;
        let frac = match f.size {
            0 => 1.0,
            _ => frac,
        };
        let bar = Rect::from_min_size(pos2(r[3].left(), r[3].center().y - 2.0), vec2(r[3].width() - 64.0, 4.0));
        let tint = match frac >= 1.0 {
            true => th.green,
            false => th.blue,
        };
        widgets::bar(ui.painter(), bar, frac, tint, th.track);
        cell(ui, Rect::from_min_max(pos2(bar.right(), r[3].top()), r[3].max), &format!("{:.0}%", frac * 100.0), true, th.dim, Face::Mono);
    });
}

fn peers(app: &App, ui: &mut Ui, d: &Detail) {
    let th = app.th;
    let cols = [col("Address", 200.0, false), col("Client", 0.0, false), col("Has", 80.0, true), col("Down", 110.0, true), col("Up", 110.0, true), col("", 160.0, false)];
    table(ui, &th, &cols, d.peers.len(), |ui, i, r| {
        let p = &d.peers[i];
        cell(ui, r[0], &p.addr.to_string(), false, th.text, Face::Mono);
        cell(ui, r[1], &p.client, false, th.text, Face::Ui);
        cell(ui, r[2], &format!("{:.0}%", p.progress * 100.0), true, th.dim, Face::Mono);
        let rate = |n: u64| match n {
            0 => "\u{2013}".to_string(),
            n => widgets::speed(n),
        };
        cell(ui, r[3], &rate(p.down), true, th.dim, Face::Mono);
        cell(ui, r[4], &rate(p.up), true, th.dim, Face::Mono);
        let how = match (p.incoming, p.encrypted) {
            (true, true) => "incoming \u{b7} encrypted",
            (true, false) => "incoming",
            (false, true) => "outgoing \u{b7} encrypted",
            (false, false) => "outgoing",
        };
        cell(ui, r[5], how, false, th.faint, Face::Ui);
    });
}

fn trackers(app: &App, ui: &mut Ui, v: &View, d: &Detail) {
    let th = app.th;
    let cols = [col("Source", 0.0, false), col("Status", 220.0, false), col("Peers", 70.0, true), col("Seeds", 70.0, true), col("Leechers", 80.0, true), col("Next", 80.0, true)];
    let dht = match (v.private, app.totals.dht_nodes) {
        (true, _) => "Off for private torrents".to_string(),
        (false, Some(n)) => format!("Working \u{b7} {} nodes", widgets::count(n)),
        (false, None) => "Turned off in settings".to_string(),
    };
    let rows = d.trackers.len() + 1;
    table(ui, &th, &cols, rows, |ui, i, r| {
        if i == 0 {
            cell(ui, r[0], "DHT (trackerless)", false, th.text, Face::Ui);
            cell(ui, r[1], &dht, false, th.dim, Face::Ui);

            return;
        }

        let t = &d.trackers[i - 1];
        let opt = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_else(|| "\u{2013}".into());
        let tint = match t.ok {
            true => th.green,
            false => th.dim,
        };
        let status = match (t.ok, t.status.as_str()) {
            (false, "Waiting" | "Announcing") => th.dim,
            (false, _) => th.red,
            _ => tint,
        };
        cell(ui, r[0], &t.url, false, th.text, Face::Mono);
        cell(ui, r[1], &t.status, false, status, Face::Ui);
        cell(ui, r[2], &t.peers.to_string(), true, th.dim, Face::Mono);
        cell(ui, r[3], &opt(t.seeders), true, th.dim, Face::Mono);
        cell(ui, r[4], &opt(t.leechers), true, th.dim, Face::Mono);
        let next = t.next_in.map(widgets::eta).unwrap_or_else(|| "\u{2013}".into());
        cell(ui, r[5], &next, true, th.dim, Face::Mono);
    });
}

fn piece_color(th: &Theme, s: PieceState, have: Color32) -> Color32 {
    match s {
        PieceState::Have => have,
        PieceState::Partial => th.amber,
        PieceState::Missing => th.track,
        PieceState::Skipped => th.bg,
    }
}

fn piece_map(ui: &Ui, th: &Theme, rect: Rect, v: &View, d: &Detail) {
    let n = d.pieces.len();
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, th.track);
    if n == 0 {
        return;
    }

    let have = th.status(match v.status {
        Status::Seeding => Status::Seeding,
        _ => Status::Downloading,
    });
    let cols = (rect.width().floor() as usize).max(1);
    for c in 0..cols.min(n.max(cols)) {
        let from = c * n / cols;
        let to = ((c + 1) * n / cols).max(from + 1).min(n);
        let slice = &d.pieces[from.min(n - 1)..to];
        let got = slice.iter().filter(|s| **s == PieceState::Have).count() as f32 / slice.len() as f32;
        let state = match (slice.contains(&PieceState::Partial), got) {
            (true, _) => PieceState::Partial,
            (false, g) if g > 0.0 => PieceState::Have,
            _ => slice[0],
        };
        let color = match state {
            PieceState::Have => th.track.lerp_to_gamma(have, 0.35 + 0.65 * got),
            s => piece_color(th, s, have),
        };
        let x0 = rect.left() + c as f32 * rect.width() / cols as f32;
        let x1 = rect.left() + (c + 1) as f32 * rect.width() / cols as f32;
        painter.rect_filled(Rect::from_min_max(pos2(x0, rect.top()), pos2(x1 + 0.3, rect.bottom())), 0.0, color);
    }
}

fn availability(ui: &Ui, th: &Theme, rect: Rect, d: &Detail) {
    let n = d.availability.len();
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 1.0, th.track);
    let cols = (rect.width().floor() as usize).max(1);
    for c in (0..cols).filter(|_| n > 0) {
        let from = c * n / cols;
        let to = ((c + 1) * n / cols).max(from + 1).min(n);
        let lo = d.availability[from.min(n - 1)..to].iter().copied().min().unwrap_or(0);
        let k = (lo.min(6) as f32 / 6.0).sqrt();
        let x0 = rect.left() + c as f32 * rect.width() / cols as f32;
        let x1 = rect.left() + (c + 1) as f32 * rect.width() / cols as f32;
        painter.rect_filled(Rect::from_min_max(pos2(x0, rect.top()), pos2(x1 + 0.3, rect.bottom())), 0.0, th.track.lerp_to_gamma(th.faint, k));
    }
}

fn legend(ui: &Ui, th: &Theme, pos: egui::Pos2, v: &View) -> f32 {
    let have = match v.status {
        Status::Seeding => th.green,
        _ => th.blue,
    };
    let mut x = pos.x;
    for (color, text) in [(have, "Have"), (th.amber, "In progress"), (th.track, "Missing")] {
        ui.painter().rect_filled(Rect::from_center_size(pos2(x + 4.0, pos.y), egui::Vec2::splat(8.0)), 1.5, color);
        let g = galley(ui, text, SMALL, 400.0, th.dim, Face::Ui);
        x = paint(ui.painter(), pos2(x + 14.0, pos.y), Align2::LEFT_CENTER, g).right() + 16.0;
    }

    x
}

fn fact(ui: &mut Ui, th: &Theme, x: f32, y: f32, w: f32, key: &str, val: &str, mono: bool) -> egui::Response {
    paint(ui.painter(), pos2(x, y), Align2::LEFT_CENTER, galley(ui, key, SMALL, 400.0, th.faint, Face::Ui));
    let face = match mono {
        true => Face::Mono,
        false => Face::Ui,
    };
    let size = match mono {
        true => MONO,
        false => SMALL + 0.5,
    };
    let g = widgets::clipped(ui, val, size, 400.0, th.text, face, w - 112.0);
    let r = paint(ui.painter(), pos2(x + 104.0, y), Align2::LEFT_CENTER, g);

    ui.interact(r.expand(2.0), ui.scope_id().with(key), Sense::click())
}

fn overview(app: &App, ui: &mut Ui, v: &View, d: &Detail, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    let area = ui.max_rect().shrink2(vec2(20.0, 14.0));
    let caption = format!("{} pieces \u{d7} {}", widgets::count(v.pieces), widgets::bytes(v.piece_length));
    let cap = match v.pieces {
        0 => "Piece map appears once the torrent info arrives".to_string(),
        _ => caption,
    };
    paint(ui.painter(), area.left_top(), Align2::LEFT_TOP, galley(ui, "Pieces", SMALL, 560.0, th.text, Face::Ui));
    paint(ui.painter(), pos2(area.right(), area.top()), Align2::RIGHT_TOP, galley(ui, &cap, SMALL, 400.0, th.faint, Face::Ui));
    let map = Rect::from_min_size(area.left_top() + vec2(0.0, 22.0), vec2(area.width(), 30.0));
    piece_map(ui, &th, map, v, d);
    let avail = Rect::from_min_size(pos2(map.left(), map.bottom() + 4.0), vec2(map.width(), 5.0));
    availability(ui, &th, avail, d);
    let lx = legend(ui, &th, pos2(map.left(), avail.bottom() + 14.0), v);
    let g = galley(ui, "Thin bar: how many peers have each part", SMALL, 400.0, th.faint, Face::Ui);
    paint(ui.painter(), pos2(lx + 8.0, avail.bottom() + 14.0), Align2::LEFT_CENTER, g);

    let top = avail.bottom() + 40.0;
    let half = area.width() / 2.0;
    let wasted = match v.hash_fails {
        0 => widgets::bytes(v.wasted),
        n => format!("{} ({n} failed pieces)", widgets::bytes(v.wasted)),
    };
    let left = [
        ("Size", widgets::bytes(v.size)),
        ("Downloaded", widgets::bytes(v.downloaded)),
        ("Uploaded", widgets::bytes(v.uploaded)),
        ("Ratio", format!("{:.2}", v.ratio)),
        ("Wasted", wasted),
    ];
    for (i, (k, val)) in left.iter().enumerate() {
        fact(ui, &th, area.left(), top + i as f32 * 22.0, half, k, val, false);
    }

    let done = v.completed.map(widgets::date).unwrap_or_else(|| "\u{2013}".into());
    let rx = area.left() + half;
    let save = fact(ui, &th, rx, top, half, "Saved to", &widgets::home_path(&v.save), false).on_hover_text("Open folder").on_hover_cursor(egui::CursorIcon::PointingHand);
    if save.clicked() {
        cmds.push(Cmd::OpenFolder(v.id));
    }

    fact(ui, &th, rx, top + 22.0, half, "Added", &widgets::date(v.added), false);
    fact(ui, &th, rx, top + 44.0, half, "Completed", &done, false);
    let hash = fact(ui, &th, rx, top + 66.0, half, "Info hash", &v.hash, true).on_hover_text("Copy").on_hover_cursor(egui::CursorIcon::PointingHand);
    if hash.clicked() {
        cmds.push(Cmd::CopyHash(v.id));
    }

    let note = match (v.private, v.comment.trim().is_empty()) {
        (true, true) => "Private torrent".to_string(),
        (true, false) => format!("Private \u{b7} {}", v.comment.trim()),
        (false, false) => v.comment.trim().to_string(),
        (false, true) => "\u{2013}".to_string(),
    };
    fact(ui, &th, rx, top + 88.0, half, "Comment", &note, false);
}

fn header(app: &mut App, ui: &mut Ui, v: &View, d: &Detail, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    let rect = Rect::from_min_size(ui.max_rect().min, vec2(ui.max_rect().width(), HEAD));
    ui.painter().rect_filled(rect, 0.0, th.chrome.lerp_to_gamma(th.bg, 0.5));
    ui.painter().line_segment([rect.left_top() + vec2(0.0, 0.5), rect.right_top() + vec2(0.0, 0.5)], Stroke::new(1.0, th.line));
    ui.painter().line_segment([rect.left_bottom() - vec2(0.0, 0.5), rect.right_bottom() - vec2(0.0, 0.5)], Stroke::new(1.0, th.line));
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(18.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    row.spacing_mut().item_spacing.x = 20.0;
    let tabs = [(Tab::Overview, "Overview", None), (Tab::Files, "Files", Some(d.files.len())), (Tab::Peers, "Peers", Some(d.peers.len())), (Tab::Trackers, "Trackers", Some(d.trackers.len() + 1))];
    for (t, text, n) in tabs {
        if widgets::tab(&mut row, &th, text, n, app.tab == t).clicked() {
            app.tab = t;
        }
    }

    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if widgets::icon_button(ui, &th, Icon::Close, "Close details").clicked() {
            app.selected = None;
        }

        if widgets::icon_button(ui, &th, Icon::Magnet, "Copy magnet link").clicked() {
            cmds.push(Cmd::CopyMagnet(v.id));
        }

        if widgets::icon_button(ui, &th, Icon::Folder, "Open folder").clicked() {
            cmds.push(Cmd::OpenFolder(v.id));
        }

        ui.add_space(10.0);
        let w = (ui.available_width() - 20.0).max(40.0);
        let g = widgets::clipped(ui, &v.name, UI, 500.0, th.dim, Face::Ui, w);
        let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
        ui.painter().galley(r.min, g, Color32::PLACEHOLDER);
    });
}

pub fn show(app: &mut App, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
    let (v, d) = match (app.selected.and_then(|id| app.view(id)).cloned(), app.detail.clone()) {
        (Some(v), Some(d)) => (v, d),
        _ => return,
    };
    let full = ui.max_rect();
    ui.expand_to_include_rect(full);
    header(app, ui, &v, &d, cmds);
    let body = ui.max_rect().with_min_y(ui.max_rect().top() + HEAD);
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
    match app.tab {
        Tab::Overview => overview(app, &mut inner, &v, &d, cmds),
        Tab::Files => files(app, &mut inner, &v, &d, cmds),
        Tab::Peers => peers(app, &mut inner, &d),
        Tab::Trackers => trackers(app, &mut inner, &v, &d),
    }
}

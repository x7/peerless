use egui::{Align2, Rect, Sense, Stroke, Ui, pos2, vec2};
use peerless_core::torrent::Status;
use peerless_core::view::View;

use crate::app::{App, Cmd, Filter};
use crate::theme::{self, Face, MONO, SMALL, Theme, UI};
use crate::widgets::{self, Icon, Kind, galley, paint};

const ROW: f32 = 64.0;
const SPEEDS: f32 = 150.0;

pub fn status_line(v: &View) -> String {
    let pct = v.progress * 100.0;
    let of = format!("{} of {}", widgets::bytes(v.done), widgets::bytes(v.size));
    match v.status {
        Status::Metadata => match v.meta_parts {
            (_, 0) => format!("Getting torrent info from peers \u{b7} {} connected", v.peers),
            (d, t) => format!("Getting torrent info \u{b7} {d} of {t} parts"),
        },
        Status::Checking => format!("Checking files \u{b7} {:.0}%", v.checking * 100.0),
        Status::Downloading => {
            let left = v.eta.map(|e| format!(" \u{b7} {} left", widgets::eta(e))).unwrap_or_default();
            format!("{of} ({pct:.1}%){left} \u{b7} {}", widgets::plural(v.peers, "peer"))
        }
        Status::Seeding => format!("{} \u{b7} ratio {:.2} \u{b7} {}", widgets::bytes(v.size), v.ratio, widgets::plural(v.peers, "peer")),
        Status::Paused => match v.size {
            0 => "Waiting for torrent info".into(),
            _ => format!("{of} ({pct:.1}%)"),
        },
        Status::Error => format!("Stopped: {}", v.error.clone().unwrap_or_else(|| "unknown error".into())),
    }
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Metadata => "Fetching info",
        Status::Checking => "Checking",
        Status::Downloading => "Downloading",
        Status::Seeding => "Seeding",
        Status::Paused => "Paused",
        Status::Error => "Error",
    }
}

fn bar_frac(v: &View) -> f32 {
    match v.status {
        Status::Checking => v.checking,
        Status::Metadata => match v.meta_parts {
            (_, 0) => 0.0,
            (d, t) => d as f32 / t as f32,
        },
        _ => v.progress,
    }
}

fn speeds(ui: &Ui, th: &Theme, rect: Rect, v: &View) {
    let x = rect.right() - 52.0;
    for (i, (ic, rate, color)) in [(Icon::Down, v.down, th.blue), (Icon::Up, v.up, th.green)].into_iter().enumerate() {
        let y = rect.top() + 22.0 + i as f32 * 18.0;
        let live = rate > 0;
        let tint = match live {
            true => color,
            false => th.faint,
        };
        let text = match live {
            true => widgets::speed(rate),
            false => "\u{2013}".into(),
        };
        let face = match live {
            true => Face::MonoMedium,
            false => Face::Mono,
        };
        let g = galley(ui, &text, MONO, 400.0, theme::pick(live, th.text, th.faint), face);
        let r = paint(ui.painter(), pos2(x - 8.0, y), Align2::RIGHT_CENTER, g);
        widgets::icon(ui.painter(), Rect::from_center_size(pos2(r.left() - 10.0, y), egui::Vec2::splat(10.0)), ic, tint);
    }
}

fn row(app: &App, ui: &mut Ui, v: &View, cmds: &mut Vec<Cmd>) -> egui::Response {
    let th = app.th;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let selected = app.selected == Some(v.id);
    let fill = match (selected, resp.hovered()) {
        (true, _) => Some(th.selected),
        (false, true) => Some(th.hover),
        _ => None,
    };
    if let Some(f) = fill {
        ui.painter().rect_filled(rect, 0.0, f);
    }

    let left = rect.left() + 20.0;
    let text_w = rect.width() - SPEEDS - 40.0;
    let color = th.status(v.status);
    let word = galley(ui, status_word(v.status), SMALL, 560.0, color, Face::Ui);
    let word_w = word.size().x;
    let name = widgets::clipped(ui, &v.name, UI + 0.5, 520.0, th.text, Face::Ui, text_w);
    paint(ui.painter(), pos2(left, rect.top() + 18.0), Align2::LEFT_CENTER, name);
    paint(ui.painter(), pos2(left, rect.top() + 38.0), Align2::LEFT_CENTER, word);
    let detail = widgets::clipped(ui, &format!("\u{b7}  {}", status_line(v)), SMALL, 400.0, th.dim, Face::Ui, text_w - word_w - 8.0);
    paint(ui.painter(), pos2(left + word_w + 6.0, rect.top() + 38.0), Align2::LEFT_CENTER, detail);

    let bar = Rect::from_min_max(pos2(left, rect.bottom() - 11.0), pos2(rect.right() - SPEEDS - 20.0, rect.bottom() - 8.0));
    widgets::bar(ui.painter(), bar, bar_frac(v), color, th.track);
    speeds(ui, &th, rect, v);
    toggle_button(app, ui, rect, v, &resp, cmds);
    ui.painter().line_segment([pos2(rect.left(), rect.bottom() - 0.5), pos2(rect.right(), rect.bottom() - 0.5)], Stroke::new(1.0, th.line.gamma_multiply(0.6)));

    resp
}

fn toggle_button(app: &App, ui: &mut Ui, rect: Rect, v: &View, row: &egui::Response, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    let area = Rect::from_center_size(pos2(rect.right() - 26.0, rect.center().y - 2.0), egui::Vec2::splat(28.0));
    let over = ui.rect_contains_pointer(area);
    if !row.hovered() && !over {
        return;
    }

    let paused = matches!(v.status, Status::Paused | Status::Error);
    let ic = match paused {
        true => Icon::Play,
        false => Icon::Pause,
    };
    let resp = ui.interact(area, ui.scope_id().with(("toggle", v.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(area, 4.0, th.line);
    }

    widgets::icon(ui.painter(), Rect::from_center_size(area.center(), egui::Vec2::splat(12.0)), ic, th.text);
    if resp.clicked() {
        cmds.push(Cmd::Toggle(v.id));
    }
}

fn context_menu(app: &App, resp: &egui::Response, v: &View, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    resp.context_menu(|ui| {
        let paused = matches!(v.status, Status::Paused | Status::Error);
        let items: Vec<(Icon, &str, Cmd)> = vec![
            match paused {
                true => (Icon::Play, "Resume", Cmd::Resume(v.id)),
                false => (Icon::Pause, "Pause", Cmd::Pause(v.id)),
            },
            (Icon::Folder, "Open folder", Cmd::OpenFolder(v.id)),
            (Icon::Magnet, "Copy magnet link", Cmd::CopyMagnet(v.id)),
            (Icon::Copy, "Copy info hash", Cmd::CopyHash(v.id)),
            (Icon::Recheck, "Check files again", Cmd::Recheck(v.id)),
            (Icon::Trash, "Remove\u{2026}", Cmd::AskRemove(v.id)),
        ];
        for (i, (ic, text, cmd)) in items.into_iter().enumerate() {
            if i == 5 {
                ui.separator();
            }

            if widgets::menu_item(ui, &th, Some(ic), text).clicked() {
                cmds.push(cmd);
                ui.close();
            }
        }
    });
}

fn empty_text(f: Filter, searching: bool) -> (&'static str, &'static str) {
    if searching {
        return ("No matches", "Nothing in this list has that name.");
    }

    match f {
        Filter::All => ("No torrents yet", "Drop a .torrent file here, paste a magnet link with Ctrl+V, or use the buttons below."),
        Filter::Downloading => ("Nothing downloading", "Active downloads show up here."),
        Filter::Seeding => ("Nothing seeding", "Finished torrents keep sharing from here until you pause them."),
        Filter::Paused => ("Nothing paused", "Paused torrents wait here until you resume them."),
        Filter::Errors => ("No errors", "Torrents that stop because of a problem show up here."),
    }
}

fn empty(app: &App, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    let (title, body) = empty_text(app.filter, !app.search.trim().is_empty());
    let rect = ui.max_rect();
    let c = pos2(rect.center().x, rect.top() + rect.height() * 0.4);
    paint(ui.painter(), c, Align2::CENTER_BOTTOM, galley(ui, title, 16.0, 560.0, th.text, Face::Ui));
    paint(ui.painter(), c + vec2(0.0, 10.0), Align2::CENTER_TOP, galley(ui, body, UI, 400.0, th.dim, Face::Ui));
    if app.filter != Filter::All || !app.search.trim().is_empty() {
        return;
    }

    let area = Rect::from_center_size(c + vec2(0.0, 62.0), vec2(260.0, 34.0));
    let mut b = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::left_to_right(egui::Align::Center)));
    if widgets::button(&mut b, &th, "Open torrent", Kind::Primary).clicked() {
        cmds.push(Cmd::OpenFiles);
    }

    if widgets::button(&mut b, &th, "Magnet link", Kind::Plain).clicked() {
        cmds.push(Cmd::PasteMagnet(String::new()));
    }
}

pub fn show(app: &mut App, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
    let th = app.th;
    ui.painter().rect_filled(ui.max_rect(), 0.0, th.bg);
    let list = app.visible();
    if list.is_empty() {
        empty(app, ui, cmds);
        return;
    }

    let mut clicked = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW, list.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for v in &list[range] {
            let resp = row(app, ui, v, cmds);
            if resp.clicked() || resp.secondary_clicked() {
                clicked = Some(v.id);
            }

            if resp.double_clicked() {
                cmds.push(Cmd::OpenFolder(v.id));
            }

            context_menu(app, &resp, v, cmds);
        }
    });
    if let Some(id) = clicked {
        cmds.push(Cmd::Select(id));
    }
}

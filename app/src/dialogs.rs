use egui::{Align2, Key, Rect, Sense, Stroke, Ui, pos2, vec2};
use peerless_core::metainfo::Metainfo;
use peerless_core::mse::Encryption;
use peerless_core::session::Settings;

use crate::app::{App, Cmd};
use crate::theme::{self, Face, SMALL, Theme, UI};
use crate::widgets::{self, Kind, galley, paint};

pub struct AddDialog {
    pub bytes: Vec<u8>,
    pub meta: Metainfo,
    pub save: String,
    pub wanted: Vec<bool>,
    pub start: bool,
}

impl AddDialog {
    pub fn new(bytes: Vec<u8>, meta: Metainfo, save: String) -> AddDialog {
        let n = meta.info.files.len();

        AddDialog { bytes, meta, save, wanted: vec![true; n], start: true }
    }
}

pub struct MagnetDialog {
    pub text: String,
    pub save: String,
    pub start: bool,
    pub error: Option<String>,
}

pub enum Dialog {
    Add(AddDialog),
    Magnet(MagnetDialog),
    Remove { id: u64, name: String, delete: bool },
    Settings(Settings),
}

fn title(ui: &mut Ui, th: &Theme, text: &str, sub: Option<&str>) {
    widgets::label(ui, text, 17.0, 600.0, th.text, Face::Ui);
    if let Some(s) = sub {
        ui.add_space(2.0);
        widgets::label(ui, s, UI, 400.0, th.dim, Face::Ui);
    }

    ui.add_space(14.0);
}

fn field_label(ui: &mut Ui, th: &Theme, text: &str) {
    widgets::label(ui, text, SMALL, 500.0, th.dim, Face::Ui);
    ui.add_space(2.0);
}

fn folder_row(ui: &mut Ui, th: &Theme, label: &str, path: &mut String, cmds: &mut Vec<Cmd>) {
    field_label(ui, th, label);
    ui.horizontal(|ui| {
        let w = ui.available_width() - 104.0;
        ui.add_sized([w, 32.0], egui::TextEdit::singleline(path).align(egui::Align2::LEFT_CENTER).margin(egui::Margin::symmetric(8, 0)));
        if widgets::button(ui, th, "Change\u{2026}", Kind::Plain).clicked() {
            cmds.push(Cmd::PickFolder);
        }
    });
}

fn footer(ui: &mut Ui, th: &Theme, ok: &str, kind: Kind, enabled: bool, left: impl FnOnce(&mut Ui)) -> Option<bool> {
    ui.add_space(18.0);
    let mut out = None;
    ui.horizontal(|ui| {
        left(ui);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let kind = match enabled {
                true => kind,
                false => Kind::Plain,
            };
            if widgets::button(ui, th, ok, kind).clicked() && enabled {
                out = Some(true);
            }

            if widgets::button(ui, th, "Cancel", Kind::Plain).clicked() {
                out = Some(false);
            }
        });
    });
    let enter = ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
    if enter && enabled && out.is_none() {
        out = Some(true);
    }

    out
}

fn file_list(ui: &mut Ui, th: &Theme, d: &mut AddDialog) {
    let files = &d.meta.info.files;
    let rect = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 220.0f32.min(files.len() as f32 * 28.0 + 2.0)));
    ui.painter().rect(rect, 4.0, th.field, Stroke::new(1.0, th.line), egui::StrokeKind::Inside);
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(1.0)).layout(egui::Layout::top_down(egui::Align::Min)));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(&mut inner, 28.0, files.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for i in range {
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(row.shrink2(vec2(10.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let path = d.meta.info.display_path(i);
            let w = row.width() - 140.0;
            widgets::check(&mut slot, th, &mut d.wanted[i], "");
            let g = widgets::clipped(ui, &path, UI, 400.0, th.text, Face::Ui, w);
            paint(ui.painter(), pos2(row.left() + 38.0, row.center().y), Align2::LEFT_CENTER, g);
            let size = galley(ui, &widgets::bytes(files[i].length), SMALL, 400.0, th.dim, Face::Mono);
            paint(ui.painter(), pos2(row.right() - 14.0, row.center().y), Align2::RIGHT_CENTER, size);
        }
    });
    ui.advance_cursor_after_rect(rect);
}

fn add(ui: &mut Ui, th: &Theme, d: &mut AddDialog, cmds: &mut Vec<Cmd>) -> Option<bool> {
    let info = &d.meta.info;
    let picked: u64 = info.files.iter().zip(&d.wanted).filter(|(_, w)| **w).map(|(f, _)| f.length).sum();
    let files = match info.files.len() {
        1 => "1 file".to_string(),
        n => format!("{} files", widgets::count(n)),
    };
    let sub = format!("{} \u{b7} {files} \u{b7} {} pieces of {}", widgets::bytes(info.total), widgets::count(info.piece_count()), widgets::bytes(info.piece_length));
    title(ui, th, &info.name.clone(), Some(&sub));
    folder_row(ui, th, "Save to", &mut d.save, cmds);
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        field_label(ui, th, &format!("Files \u{b7} {} selected", widgets::bytes(picked)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let all = d.wanted.iter().all(|w| *w);
            let text = match all {
                true => "Select none",
                false => "Select all",
            };
            if ui.add(egui::Label::new(egui::RichText::new(text).size(SMALL).color(th.blue)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                d.wanted.iter_mut().for_each(|w| *w = !all);
            }
        });
    });
    file_list(ui, th, d);
    let any = d.wanted.iter().any(|w| *w);
    let start = &mut d.start;

    footer(ui, th, "Add", Kind::Primary, any, |ui| {
        widgets::check(ui, th, start, "Start right away");
    })
}

fn magnet(ui: &mut Ui, th: &Theme, d: &mut MagnetDialog, cmds: &mut Vec<Cmd>) -> Option<bool> {
    title(ui, th, "Add a magnet link", Some("Peerless asks other peers for the torrent info, then starts downloading."));
    field_label(ui, th, "Magnet link");
    let edit = egui::TextEdit::multiline(&mut d.text).hint_text("magnet:?xt=urn:btih:\u{2026}").font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY);
    let resp = ui.add(edit);
    if d.text.is_empty() && !resp.has_focus() && ui.memory(|m| m.focused().is_none()) {
        resp.request_focus();
    }

    if let Some(e) = &d.error {
        ui.add_space(4.0);
        widgets::label(ui, e, SMALL, 450.0, th.red, Face::Ui);
    }

    ui.add_space(12.0);
    folder_row(ui, th, "Save to", &mut d.save, cmds);
    let ok = d.text.trim().starts_with("magnet:?");
    let start = &mut d.start;

    footer(ui, th, "Add", Kind::Primary, ok, |ui| {
        widgets::check(ui, th, start, "Start right away");
    })
}

fn remove(ui: &mut Ui, th: &Theme, name: &str, delete: &mut bool) -> Option<bool> {
    title(ui, th, "Remove this torrent?", Some(name));
    widgets::check(ui, th, delete, "Also delete the downloaded files");
    let note = match *delete {
        true => "The files will be gone from disk. This can\u{2019}t be undone.",
        false => "The downloaded files stay where they are.",
    };
    ui.add_space(4.0);
    widgets::label(ui, note, SMALL, 400.0, th.dim, Face::Ui);
    let kind = match *delete {
        true => Kind::Danger,
        false => Kind::Primary,
    };

    footer(ui, th, "Remove", kind, true, |_| {})
}

fn number(ui: &mut Ui, th: &Theme, label: &str, hint: &str, value: &mut u64, max: u64) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(170.0, 30.0), Sense::hover());
        paint(ui.painter(), pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER, galley(ui, label, UI, 400.0, th.text, Face::Ui));
        ui.add_sized([96.0, 28.0], egui::DragValue::new(value).range(0..=max).speed(1.0));
        widgets::label(ui, hint, SMALL, 400.0, th.faint, Face::Ui);
    });
}

fn radio(ui: &mut Ui, th: &Theme, on: bool, text: &str) -> bool {
    let g = galley(ui, text, UI, 400.0, th.text, Face::Ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 26.0, 22.0), Sense::click());
    let c = pos2(rect.left() + 8.0, rect.center().y);
    ui.painter().circle(c, 7.0, th.field, Stroke::new(1.0, theme::pick(on, th.blue, th.faint)));
    if on {
        ui.painter().circle_filled(c, 3.5, th.blue);
    }

    paint(ui.painter(), pos2(rect.left() + 22.0, rect.center().y), Align2::LEFT_CENTER, g);

    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn choice<T: PartialEq + Clone>(ui: &mut Ui, th: &Theme, label: &str, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(170.0, 22.0), Sense::hover());
        paint(ui.painter(), pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER, galley(ui, label, UI, 400.0, th.text, Face::Ui));
        for (key, text) in options {
            if radio(ui, th, *value == *key, text) {
                *value = key.clone();
            }

            ui.add_space(10.0);
        }
    });
}

fn settings(ui: &mut Ui, th: &Theme, s: &mut Settings, cmds: &mut Vec<Cmd>) -> Option<bool> {
    title(ui, th, "Settings", None);
    let mut dir = s.download_dir.to_string_lossy().into_owned();
    folder_row(ui, th, "Downloads folder", &mut dir, cmds);
    s.download_dir = dir.into();
    ui.add_space(14.0);

    let mut port = s.port as u64;
    number(ui, th, "Listening port", "restart to apply", &mut port, 65535);
    s.port = port as u16;
    let mut peers = s.max_peers as u64;
    number(ui, th, "Peers per torrent", "", &mut peers, 500);
    s.max_peers = peers.max(1) as usize;
    number(ui, th, "Download limit", "kB/s, 0 = no limit", &mut s.down_limit, 1_000_000);
    number(ui, th, "Upload limit", "kB/s, 0 = no limit", &mut s.up_limit, 1_000_000);
    ui.add_space(8.0);
    widgets::check(ui, th, &mut s.dht, "Find peers through the DHT (restart to apply)");
    ui.add_space(4.0);
    widgets::check(ui, th, &mut s.port_forward, "Open the port on my router with UPnP / NAT-PMP (restart to apply)");
    ui.add_space(14.0);
    choice(ui, th, "Encryption", &mut s.encryption, &[(Encryption::Prefer, "Preferred"), (Encryption::Require, "Required"), (Encryption::Off, "Off")]);
    let hint = match s.encryption {
        Encryption::Prefer => "Encrypts every connection to peers that support it, falls back to plain for the rest.",
        Encryption::Require => "Only talks to peers that encrypt. Hides your traffic, but you get fewer peers.",
        Encryption::Off => "Never encrypts. Some peers and networks will refuse you.",
    };
    ui.horizontal(|ui| {
        ui.add_space(178.0);
        ui.add(egui::Label::new(egui::RichText::new(hint).size(SMALL).color(th.faint)).wrap());
    });
    ui.add_space(10.0);
    let mut theme = s.theme.clone();
    choice(ui, th, "Appearance", &mut theme, &[("light".to_string(), "Light"), ("dark".to_string(), "Dark")]);
    s.theme = theme;

    footer(ui, th, "Save", Kind::Primary, true, |_| {})
}

fn body(app: &mut App, ui: &mut Ui, cmds: &mut Vec<Cmd>) -> Option<bool> {
    let th = app.th;
    match app.dialog.as_mut()? {
        Dialog::Add(d) => add(ui, &th, d, cmds),
        Dialog::Magnet(d) => magnet(ui, &th, d, cmds),
        Dialog::Remove { name, delete, .. } => {
            let name = name.clone();
            remove(ui, &th, &name, delete)
        }
        Dialog::Settings(s) => settings(ui, &th, s, cmds),
    }
}

fn width(d: &Dialog) -> f32 {
    match d {
        Dialog::Add(_) => 620.0,
        Dialog::Magnet(_) => 560.0,
        Dialog::Remove { .. } => 440.0,
        Dialog::Settings(_) => 560.0,
    }
}

pub fn show(app: &mut App, ctx: &egui::Context) -> Option<Cmd> {
    let w = width(app.dialog.as_ref()?);
    let th = app.th;
    let mut cmds = Vec::new();
    let frame = egui::Frame::new().fill(th.bg).stroke(Stroke::new(1.0, th.line)).corner_radius(6.0).inner_margin(22.0).shadow(ctx.global_style().visuals.window_shadow);
    let backdrop = egui::Color32::from_black_alpha(match th.dark {
        true => 120,
        false => 60,
    });
    let res = egui::Modal::new(egui::Id::unique("dialog")).frame(frame).backdrop_color(backdrop).show(ctx, |ui| {
        ui.set_width(w);
        body(app, ui, &mut cmds)
    });
    let mut out = cmds.pop();
    let escaped = res.should_close();
    match (res.inner, escaped) {
        (Some(true), _) => out = Some(Cmd::Confirm),
        (Some(false), _) | (None, true) => app.dialog = None,
        _ => {}
    }

    out
}

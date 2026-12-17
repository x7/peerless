use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use egui::{Align2, Key, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};
use peerless_core::metainfo::Metainfo;
use peerless_core::portmap::Forward;
use peerless_core::session::{Session, Settings, Source, Totals};
use peerless_core::torrent::Status;
use peerless_core::view::{Detail, View};

use crate::dialogs::{AddDialog, Dialog, MagnetDialog};
use crate::theme::{Face, Theme, UI};
use crate::widgets::{self, Icon, galley, paint};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Downloading,
    Seeding,
    Paused,
    Errors,
}

impl Filter {
    pub fn keeps(self, v: &View) -> bool {
        match self {
            Filter::All => true,
            Filter::Downloading => matches!(v.status, Status::Downloading | Status::Metadata | Status::Checking),
            Filter::Seeding => v.status == Status::Seeding,
            Filter::Paused => v.status == Status::Paused,
            Filter::Errors => v.status == Status::Error,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Downloading => "Downloading",
            Filter::Seeding => "Seeding",
            Filter::Paused => "Paused",
            Filter::Errors => "Errors",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Added,
    Name,
    Progress,
    Size,
    Speed,
}

impl Sort {
    const ALL: [Sort; 5] = [Sort::Added, Sort::Name, Sort::Progress, Sort::Size, Sort::Speed];

    fn label(self) -> &'static str {
        match self {
            Sort::Added => "Date added",
            Sort::Name => "Name",
            Sort::Progress => "Progress",
            Sort::Size => "Size",
            Sort::Speed => "Speed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Files,
    Peers,
    Trackers,
}

pub enum Picked {
    Torrents(Vec<PathBuf>),
    Folder(PathBuf),
}

pub enum Cmd {
    Select(u64),
    OpenFiles,
    PasteMagnet(String),
    Pause(u64),
    Resume(u64),
    Toggle(u64),
    AskRemove(u64),
    Remove(u64, bool),
    Recheck(u64),
    OpenFolder(u64),
    CopyMagnet(u64),
    CopyHash(u64),
    SetWanted(u64, usize, bool),
    Settings,
    PickFolder,
    Confirm,
}

pub struct Notice {
    pub text: String,
    pub err: bool,
    pub until: f64,
}

pub struct App {
    pub session: Arc<Session>,
    pub th: Theme,
    pub views: Vec<View>,
    pub detail: Option<Detail>,
    pub totals: Totals,
    pub selected: Option<u64>,
    pub filter: Filter,
    pub sort: Sort,
    pub search: String,
    pub tab: Tab,
    pub dialog: Option<Dialog>,
    pub notice: Option<Notice>,
    queue: Vec<PathBuf>,
    last_poll: f64,
    last_status: HashMap<u64, Status>,
    incoming: Receiver<String>,
    picked_tx: Sender<Picked>,
    picked_rx: Receiver<Picked>,
    _self_tx: Sender<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext, session: Arc<Session>, incoming: Receiver<String>, self_tx: Sender<String>) -> App {
        crate::theme::install_fonts(&cc.egui_ctx);
        let th = Theme::named(&session.settings().theme);
        th.apply(&cc.egui_ctx);
        let (picked_tx, picked_rx) = std::sync::mpsc::channel();

        App {
            session,
            th,
            views: Vec::new(),
            detail: None,
            totals: Totals::default(),
            selected: None,
            filter: Filter::All,
            sort: Sort::Added,
            search: String::new(),
            tab: Tab::Overview,
            dialog: None,
            notice: None,
            queue: Vec::new(),
            last_poll: -1.0,
            last_status: HashMap::new(),
            incoming,
            picked_tx,
            picked_rx,
            _self_tx: self_tx,
        }
    }

    pub fn say(&mut self, ctx: &egui::Context, text: impl Into<String>, err: bool) {
        let now = ctx.input(|i| i.time);
        self.notice = Some(Notice { text: text.into(), err, until: now + 6.0 });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if now - self.last_poll < 0.4 {
            return;
        }

        self.last_poll = now;
        self.views = self.session.views();
        self.totals = self.session.totals();
        self.detail = self.selected.and_then(|id| self.session.detail(id));
        if self.selected.is_some_and(|id| !self.views.iter().any(|v| v.id == id)) {
            self.selected = None;
            self.detail = None;
        }

        self.watch_finished(ctx);
    }

    fn watch_finished(&mut self, ctx: &egui::Context) {
        let mut done = Vec::new();
        for v in &self.views {
            let before = self.last_status.insert(v.id, v.status);
            if before == Some(Status::Downloading) && v.status == Status::Seeding {
                done.push(v.name.clone());
            }
        }

        for name in done {
            self.say(ctx, format!("Finished downloading \u{201c}{name}\u{201d}"), false);
            notify(&name);
        }
    }

    pub fn visible(&self) -> Vec<View> {
        let needle = self.search.trim().to_lowercase();
        let mut out: Vec<View> = self.views.iter().filter(|v| self.filter.keeps(v) && (needle.is_empty() || v.name.to_lowercase().contains(&needle))).cloned().collect();
        match self.sort {
            Sort::Added => out.sort_by_key(|v| std::cmp::Reverse((v.added, v.id))),
            Sort::Name => out.sort_by_key(|v| v.name.to_lowercase()),
            Sort::Progress => out.sort_by(|a, b| a.progress.total_cmp(&b.progress)),
            Sort::Size => out.sort_by_key(|v| std::cmp::Reverse(v.size)),
            Sort::Speed => out.sort_by_key(|v| std::cmp::Reverse(v.down + v.up)),
        }

        out
    }

    pub fn view(&self, id: u64) -> Option<&View> {
        self.views.iter().find(|v| v.id == id)
    }

    fn take_incoming(&mut self, ctx: &egui::Context) {
        while let Ok(item) = self.incoming.try_recv() {
            if item.starts_with("magnet:") {
                self.handle(ctx, Cmd::PasteMagnet(item));
                continue;
            }

            self.queue.push(PathBuf::from(item));
        }

        while let Ok(p) = self.picked_rx.try_recv() {
            self.picked(p);
        }

        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        self.queue.extend(dropped);
        if self.dialog.is_none() && !self.queue.is_empty() {
            let path = self.queue.remove(0);
            self.open_torrent(ctx, path);
        }
    }

    fn picked(&mut self, p: Picked) {
        match p {
            Picked::Torrents(paths) => self.queue.extend(paths),
            Picked::Folder(dir) => self.set_folder(dir),
        }
    }

    fn set_folder(&mut self, dir: PathBuf) {
        let s = dir.to_string_lossy().into_owned();
        match self.dialog.as_mut() {
            Some(Dialog::Add(d)) => d.save = s,
            Some(Dialog::Magnet(d)) => d.save = s,
            Some(Dialog::Settings(d)) => d.download_dir = dir,
            _ => {}
        }
    }

    fn open_torrent(&mut self, ctx: &egui::Context, path: PathBuf) {
        let parsed = std::fs::read(&path).map_err(anyhow::Error::from).and_then(|b| Metainfo::parse(&b).map(|m| (b, m)));
        let (bytes, meta) = match parsed {
            Ok(r) => r,
            Err(e) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.say(ctx, format!("Couldn\u{2019}t open {name}: {e}"), true);

                return;
            }
        };
        let save = self.session.settings().download_dir.to_string_lossy().into_owned();
        self.dialog = Some(Dialog::Add(AddDialog::new(bytes, meta, save)));
    }

    fn pick_files(&self) {
        let tx = self.picked_tx.clone();
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new().set_title("Open torrent").add_filter("Torrent files", &["torrent"]).pick_files();
            if let Some(f) = files {
                let _ = tx.send(Picked::Torrents(f));
            }
        });
    }

    fn pick_folder(&self) {
        let tx = self.picked_tx.clone();
        std::thread::spawn(move || {
            if let Some(dir) = rfd::FileDialog::new().set_title("Choose a folder").pick_folder() {
                let _ = tx.send(Picked::Folder(dir));
            }
        });
    }

    pub fn handle(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let s = self.session.clone();
        match cmd {
            Cmd::Select(id) => self.selected = Some(id),
            Cmd::OpenFiles => self.pick_files(),
            Cmd::PasteMagnet(text) => {
                let save = s.settings().download_dir.to_string_lossy().into_owned();
                self.dialog = Some(Dialog::Magnet(MagnetDialog { text, save, start: true, error: None }));
            }
            Cmd::Pause(id) => s.pause(id),
            Cmd::Resume(id) => s.resume(id),
            Cmd::Toggle(id) => self.toggle(id),
            Cmd::AskRemove(id) => {
                let name = self.view(id).map(|v| v.name.clone()).unwrap_or_default();
                self.dialog = Some(Dialog::Remove { id, name, delete: false });
            }
            Cmd::Remove(id, delete) => {
                s.remove(id, delete);
                self.selected = self.selected.filter(|x| *x != id);
            }
            Cmd::Recheck(id) => s.recheck(id),
            Cmd::OpenFolder(id) => self.open_folder(ctx, id),
            Cmd::CopyMagnet(id) => self.copy(ctx, s.magnet(id), "Magnet link copied"),
            Cmd::CopyHash(id) => self.copy(ctx, self.view(id).map(|v| v.hash.clone()), "Info hash copied"),
            Cmd::SetWanted(id, file, on) => s.set_wanted(id, file, on),
            Cmd::Settings => self.dialog = Some(Dialog::Settings(s.settings())),
            Cmd::PickFolder => self.pick_folder(),
            Cmd::Confirm => self.confirm(ctx),
        }

        self.last_poll = -1.0;
    }

    fn copy(&mut self, ctx: &egui::Context, text: Option<String>, done: &str) {
        if let Some(t) = text {
            ctx.copy_text(t);
            self.say(ctx, done, false);
        }
    }

    fn toggle(&self, id: u64) {
        let paused = self.view(id).is_some_and(|v| matches!(v.status, Status::Paused | Status::Error));
        match paused {
            true => self.session.resume(id),
            false => self.session.pause(id),
        }
    }

    fn save_settings(&mut self, ctx: &egui::Context, new: Settings) {
        let old = self.session.settings();
        if new.theme != old.theme {
            self.th = Theme::named(&new.theme);
            self.th.apply(ctx);
        }

        let restart = new.port != old.port || new.dht != old.dht;
        self.session.set_settings(new);
        if restart {
            self.say(ctx, "Port and DHT changes take effect next time Peerless starts", false);
        }
    }

    fn open_folder(&mut self, ctx: &egui::Context, id: u64) {
        let v = match self.view(id) {
            Some(v) => v,
            None => return,
        };
        let inner = v.save.join(&v.name);
        let target = match inner.is_dir() {
            true => inner,
            false => v.save.clone(),
        };
        if open::that_detached(&target).is_err() {
            self.say(ctx, format!("Couldn\u{2019}t open {}", target.display()), true);
        }
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let d = match self.dialog.take() {
            Some(d) => d,
            None => return,
        };
        let res = match d {
            Dialog::Add(a) => self.add_file(a),
            Dialog::Magnet(m) => self.add_magnet(m),
            Dialog::Remove { id, delete, .. } => {
                self.handle(ctx, Cmd::Remove(id, delete));
                Ok(())
            }
            Dialog::Settings(new) => {
                self.save_settings(ctx, new);
                Ok(())
            }
        };
        if let Err((d, msg)) = res {
            self.dialog = d;
            self.say(ctx, msg, true);
        }
    }

    fn add_file(&mut self, a: AddDialog) -> Result<(), (Option<Dialog>, String)> {
        let save = Some(PathBuf::from(a.save.trim()));
        let id = match self.session.add(Source::File(a.bytes.clone()), save, !a.start) {
            Ok(id) => id,
            Err(e) => return Err((None, e.to_string())),
        };
        for (i, _) in a.wanted.iter().enumerate().filter(|(_, w)| !**w) {
            self.session.set_wanted(id, i, false);
        }

        self.selected = Some(id);

        Ok(())
    }

    fn add_magnet(&mut self, m: MagnetDialog) -> Result<(), (Option<Dialog>, String)> {
        let save = Some(PathBuf::from(m.save.trim()));
        match self.session.add(Source::Magnet(m.text.trim().to_string()), save, !m.start) {
            Ok(id) => {
                self.selected = Some(id);
                Ok(())
            }
            Err(e) => {
                let msg = e.to_string();
                Err((Some(Dialog::Magnet(MagnetDialog { error: Some(msg.clone()), ..m })), msg))
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) -> Vec<Cmd> {
        let mut out = Vec::new();
        let typing = ctx.memory(|m| m.focused().is_some());
        let pasted: Option<String> = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Paste(t) if t.trim().starts_with("magnet:") => Some(t.trim().to_string()),
                _ => None,
            })
        });
        if let (false, Some(t), true) = (typing, pasted, self.dialog.is_none()) {
            out.push(Cmd::PasteMagnet(t));
        }

        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
            out.push(Cmd::OpenFiles);
        }

        if typing || self.dialog.is_some() {
            return out;
        }

        let sel = match self.selected {
            Some(s) => s,
            None => return self.arrows(ctx, out),
        };
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete)) {
            out.push(Cmd::AskRemove(sel));
        }

        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
            out.push(Cmd::Toggle(sel));
        }

        self.arrows(ctx, out)
    }

    fn arrows(&mut self, ctx: &egui::Context, out: Vec<Cmd>) -> Vec<Cmd> {
        let step = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown) as i32 - i.consume_key(Modifiers::NONE, Key::ArrowUp) as i32);
        if step == 0 {
            return out;
        }

        let list = self.visible();
        let pos = self.selected.and_then(|s| list.iter().position(|v| v.id == s));
        let next = match pos {
            Some(p) => (p as i32 + step).clamp(0, list.len() as i32 - 1) as usize,
            None => 0,
        };
        self.selected = list.get(next).map(|v| v.id);
        self.last_poll = -1.0;

        out
    }

    fn toolbar(&mut self, ui: &mut Ui, cmds: &mut Vec<Cmd>) {
        let th = self.th;
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, th.chrome);
        let word = galley(ui, "Peerless", 15.5, 620.0, th.text, Face::Ui);
        paint(ui.painter(), pos2(rect.left() + 18.0, rect.center().y), Align2::LEFT_CENTER, word);

        let sel = self.selected.and_then(|id| self.view(id)).map(|v| (v.id, v.status));
        let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 9.0)).with_min_x(rect.left() + 104.0)).layout(egui::Layout::left_to_right(egui::Align::Center)));
        bar.spacing_mut().item_spacing.x = 2.0;
        if widgets::tool(&mut bar, &th, Icon::Plus, "Open torrent", true).on_hover_text("Ctrl+O").clicked() {
            cmds.push(Cmd::OpenFiles);
        }

        if widgets::tool(&mut bar, &th, Icon::Magnet, "Magnet link", true).clicked() {
            cmds.push(Cmd::PasteMagnet(String::new()));
        }

        divider(&mut bar, &th);
        let paused = sel.is_some_and(|(_, s)| matches!(s, Status::Paused | Status::Error));
        if widgets::tool(&mut bar, &th, Icon::Play, "Resume", paused).clicked() {
            cmds.extend(sel.map(|(id, _)| Cmd::Resume(id)));
        }

        if widgets::tool(&mut bar, &th, Icon::Pause, "Pause", sel.is_some() && !paused).clicked() {
            cmds.extend(sel.map(|(id, _)| Cmd::Pause(id)));
        }

        if widgets::tool(&mut bar, &th, Icon::Trash, "Remove", sel.is_some()).clicked() {
            cmds.extend(sel.map(|(id, _)| Cmd::AskRemove(id)));
        }

        bar.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button(ui, &th, Icon::Gear, "Settings").clicked() {
                cmds.push(Cmd::Settings);
            }

            ui.add_space(6.0);
            self.search_box(ui);
        });
        ui.painter().line_segment([rect.left_bottom() - vec2(0.0, 0.5), rect.right_bottom() - vec2(0.0, 0.5)], Stroke::new(1.0, th.line));
    }

    fn search_box(&mut self, ui: &mut Ui) {
        let th = self.th;
        let (rect, _) = ui.allocate_exact_size(vec2(230.0, 30.0), Sense::hover());
        let id = egui::Id::unique("search");
        let focused = ui.memory(|m| m.has_focus(id));
        let line = match focused {
            true => th.dim,
            false => th.line,
        };
        ui.painter().rect(rect, 4.0, th.field, Stroke::new(1.0, line), egui::StrokeKind::Inside);
        widgets::icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), egui::Vec2::splat(13.0)), Icon::Search, th.faint);
        let inner = Rect::from_min_max(pos2(rect.left() + 28.0, rect.top() + 1.0), pos2(rect.right() - 8.0, rect.bottom() - 1.0));
        let edit = egui::TextEdit::singleline(&mut self.search).id(id).frame(egui::Frame::NONE).hint_text("Filter by name").align(egui::Align2::LEFT_CENTER).margin(egui::Margin::ZERO);
        ui.put(inner, edit);
        if ui.input(|i| i.modifiers.command && i.key_pressed(Key::F)) {
            ui.memory_mut(|m| m.request_focus(id));
        }

        if focused && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.search.clear();
            ui.memory_mut(|m| m.surrender_focus(id));
        }
    }

    fn filters(&mut self, ui: &mut Ui) {
        let th = self.th;
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, th.bg);
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.with_min_x(rect.left() + 18.0).with_max_x(rect.right() - 14.0)).layout(egui::Layout::left_to_right(egui::Align::Center)));
        row.spacing_mut().item_spacing.x = 20.0;
        let errors = self.views.iter().filter(|v| Filter::Errors.keeps(v)).count();
        for f in [Filter::All, Filter::Downloading, Filter::Seeding, Filter::Paused, Filter::Errors] {
            if f == Filter::Errors && errors == 0 && self.filter != Filter::Errors {
                continue;
            }

            let n = self.views.iter().filter(|v| f.keeps(v)).count();
            if widgets::tab(&mut row, &th, f.label(), Some(n), self.filter == f).clicked() {
                self.filter = f;
            }
        }

        row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.sort_menu(ui));
        widgets::rule(ui, ui.painter(), rect.bottom() - 0.5, &th);
    }

    fn sort_menu(&mut self, ui: &mut Ui) {
        let th = self.th;
        let text = format!("Sort: {}", self.sort.label());
        let g = galley(ui, &text, crate::theme::SMALL, 450.0, th.dim, Face::Ui);
        let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 26.0, 24.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, 4.0, th.hover);
        }

        paint(ui.painter(), pos2(rect.left() + 6.0, rect.center().y), Align2::LEFT_CENTER, g);
        let c = pos2(rect.right() - 11.0, rect.center().y);
        ui.painter().add(egui::Shape::line(vec![c + vec2(-3.5, -1.5), c + vec2(0.0, 2.0), c + vec2(3.5, -1.5)], Stroke::new(1.3, th.dim)));
        egui::Popup::menu(&resp).width(170.0).show(|ui| {
            for s in Sort::ALL {
                let mark = match s == self.sort {
                    true => "\u{2713}  ",
                    false => "    ",
                };
                if widgets::menu_item(ui, &th, None, &format!("{mark}{}", s.label())).clicked() {
                    self.sort = s;
                    ui.close();
                }
            }
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let th = self.th;
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, th.chrome);
        ui.painter().line_segment([rect.left_top() + vec2(0.0, 0.5), rect.right_top() + vec2(0.0, 0.5)], Stroke::new(1.0, th.line));
        let y = rect.center().y;
        let t = self.totals.clone();
        let settings = self.session.settings();
        let mut x = rect.left() + 18.0;
        for (ic, rate, limit, color) in [(Icon::Down, t.down, settings.down_limit, th.blue), (Icon::Up, t.up, settings.up_limit, th.green)] {
            widgets::icon(ui.painter(), Rect::from_center_size(pos2(x + 5.0, y), egui::Vec2::splat(11.0)), ic, color);
            let mut text = widgets::speed(rate);
            if limit > 0 {
                text += &format!("  (max {})", widgets::speed(limit * 1000));
            }

            let g = galley(ui, &text, crate::theme::MONO, 400.0, th.dim, Face::Mono);
            x = paint(ui.painter(), pos2(x + 14.0, y), Align2::LEFT_CENTER, g).right() + 22.0;
        }

        let dht = match t.dht_nodes {
            Some(n) => format!("DHT {} nodes", widgets::count(n)),
            None => "DHT off".into(),
        };
        let (port, tip) = port_status(&t);
        let g = galley(ui, &port, crate::theme::SMALL, 400.0, th.dim, Face::Ui);
        let port_rect = paint(ui.painter(), pos2(rect.right() - 18.0, y), Align2::RIGHT_CENTER, g);
        if let Some(tip) = tip {
            ui.interact(port_rect, ui.scope_id().with("port"), Sense::hover()).on_hover_text(tip);
        }

        let right = format!("{}   \u{b7}   {dht}   \u{b7}", widgets::plural(t.peers, "peer"));
        let g = galley(ui, &right, crate::theme::SMALL, 400.0, th.dim, Face::Ui);
        let right_rect = paint(ui.painter(), pos2(port_rect.left() - 11.0, y), Align2::RIGHT_CENTER, g);
        self.notice_text(ui, x, right_rect.left() - 24.0, y);
    }

    fn notice_text(&mut self, ui: &mut Ui, left: f32, right: f32, y: f32) {
        let now = ui.input(|i| i.time);
        let th = self.th;
        let n = match &self.notice {
            Some(n) if n.until > now => n,
            _ => {
                self.notice = None;
                return;
            }
        };
        let color = match n.err {
            true => th.red,
            false => th.text,
        };
        let g = widgets::clipped(ui, &n.text, crate::theme::SMALL, 500.0, color, Face::Ui, right - left - 16.0);
        ui.painter().circle_filled(pos2(left + 3.0, y), 3.0, color);
        paint(ui.painter(), pos2(left + 13.0, y), Align2::LEFT_CENTER, g);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    }

    fn drop_overlay(&self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }

        let th = self.th;
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
        let rect = ctx.content_rect();
        painter.rect_filled(rect, 0.0, th.bg.gamma_multiply(0.92));
        let inner = rect.shrink(18.0);
        let dash = egui::Shape::dashed_line(&[inner.left_top(), inner.right_top(), inner.right_bottom(), inner.left_bottom(), inner.left_top()], Stroke::new(1.5, th.dim), 8.0, 6.0);
        painter.extend(dash);
        let font = egui::FontId::proportional(18.0);
        painter.text(rect.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, "Drop to add", font, th.text);
        painter.text(rect.center() + vec2(0.0, 16.0), Align2::CENTER_CENTER, ".torrent files open in the add window", egui::FontId::proportional(UI), th.dim);
    }
}

fn divider(ui: &mut Ui, th: &Theme) {
    let (rect, _) = ui.allocate_exact_size(vec2(17.0, 20.0), Sense::hover());
    ui.painter().line_segment([rect.center_top(), rect.center_bottom()], Stroke::new(1.0, th.line));
}

#[cfg(windows)]
fn notify(name: &str) {
    use tauri_winrt_notification::Toast;

    let _ = Toast::new(Toast::POWERSHELL_APP_ID).title("Download finished").text1(name).show();
}

#[cfg(target_os = "macos")]
fn notify(name: &str) {
    let script = "on run argv\ndisplay notification (item 1 of argv) with title \"Download finished\"\nend run";
    let _ = std::process::Command::new("osascript").args(["-e", script, name]).stdout(std::process::Stdio::null()).spawn();
}

#[cfg(target_os = "linux")]
fn notify(name: &str) {
    let _ = std::process::Command::new("notify-send").args(["--app-name=Peerless", "Download finished", name]).stderr(std::process::Stdio::null()).spawn();
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.take_incoming(&ctx);
        self.poll(&ctx);
        let mut cmds = self.shortcuts(&ctx);

        egui::Panel::top("toolbar").exact_size(50.0).frame(egui::Frame::NONE).show_separator_line(false).show(ui, |ui| self.toolbar(ui, &mut cmds));
        egui::Panel::top("filters").exact_size(38.0).frame(egui::Frame::NONE).show_separator_line(false).show(ui, |ui| self.filters(ui));
        egui::Panel::bottom("status").exact_size(28.0).frame(egui::Frame::NONE).show_separator_line(false).show(ui, |ui| self.status_bar(ui));
        if self.selected.is_some() {
            let th = self.th;
            egui::Panel::bottom("detail")
                .resizable(true)
                .default_size(290.0)
                .size_range(170.0..=640.0)
                .frame(egui::Frame::NONE.fill(th.bg))
                .show_separator_line(false)
                .show(ui, |ui| crate::detail::show(self, ui, &mut cmds));
        }

        egui::CentralPanel::no_frame().show(ui, |ui| crate::list::show(self, ui, &mut cmds));

        if let Some(cmd) = crate::dialogs::show(self, &ctx) {
            cmds.push(cmd);
        }

        for c in cmds {
            self.handle(&ctx, c);
        }

        self.drop_overlay(&ctx);
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
}

fn port_status(t: &Totals) -> (String, Option<String>) {
    let port = t.port;
    match &t.forward {
        Forward::Off => (format!("Port {port}"), None),
        Forward::Trying => (format!("Port {port} \u{b7} opening on router\u{2026}"), None),
        Forward::Open { method, external } => {
            let public = external.map(|ip| format!(" Your public address is {ip}.")).unwrap_or_default();
            (format!("Port {port} open"), Some(format!("Forwarded on your router with {method}.{public}")))
        }
        Forward::Failed(why) => (format!("Port {port} not forwarded"), Some(format!("{why}. Downloads still work, but other peers can't connect to you, so you upload less."))),
    }
}

use std::f32::consts::TAU;
use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{Align2, Color32, CornerRadius, CursorIcon, Galley, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::theme::{Face, Theme, fmt};

pub fn galley(ui: &Ui, s: &str, size: f32, weight: f32, color: Color32, face: Face) -> Arc<Galley> {
    ui.fonts_mut(|f| f.layout_job(LayoutJob::single_section(s.to_string(), fmt(size, weight, color, face))))
}

pub fn clipped(ui: &Ui, s: &str, size: f32, weight: f32, color: Color32, face: Face, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(s.to_string(), fmt(size, weight, color, face));
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));

    ui.fonts_mut(|f| f.layout_job(job))
}

pub fn paint(painter: &Painter, pos: Pos2, align: Align2, g: Arc<Galley>) -> Rect {
    let rect = align.anchor_size(pos, g.size());
    painter.galley(rect.min, g, Color32::PLACEHOLDER);

    rect
}

pub fn label(ui: &mut Ui, s: &str, size: f32, weight: f32, color: Color32, face: Face) -> Response {
    let g = galley(ui, s, size, weight, color, face);
    let (rect, resp) = ui.allocate_exact_size(g.size(), Sense::hover());
    ui.painter().galley(rect.min, g, Color32::PLACEHOLDER);

    resp
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Magnet,
    Play,
    Pause,
    Trash,
    Gear,
    Folder,
    Copy,
    Search,
    Recheck,
    Close,
    Down,
    Up,
}

fn ring(painter: &Painter, c: Pos2, r: f32, from: f32, to: f32, stroke: Stroke) {
    let steps = 24;
    let pts: Vec<Pos2> = (0..=steps).map(|i| from + (to - from) * i as f32 / steps as f32).map(|a| c + vec2(a.cos(), a.sin()) * r).collect();
    painter.add(Shape::line(pts, stroke));
}

pub fn icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 16.0;
    let st = Stroke::new(1.5, color);
    let p = |x: f32, y: f32| c + vec2(x * s, y * s);
    match icon {
        Icon::Plus => {
            painter.line_segment([p(-6.0, 0.0), p(6.0, 0.0)], st);
            painter.line_segment([p(0.0, -6.0), p(0.0, 6.0)], st);
        }
        Icon::Magnet => {
            let thick = Stroke::new(3.2 * s.max(0.8), color);
            ring(painter, p(0.0, 0.0), 4.6 * s, 0.0, TAU / 2.0, thick);
            painter.line_segment([p(-4.6, 0.0), p(-4.6, -3.0)], thick);
            painter.line_segment([p(4.6, 0.0), p(4.6, -3.0)], thick);
            painter.rect_filled(Rect::from_min_max(p(-6.2, -7.0), p(-3.0, -4.4)), 0.5, color);
            painter.rect_filled(Rect::from_min_max(p(3.0, -7.0), p(6.2, -4.4)), 0.5, color);
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(vec![p(-4.0, -6.0), p(6.0, 0.0), p(-4.0, 6.0)], color, Stroke::NONE));
        }
        Icon::Pause => {
            painter.rect_filled(Rect::from_min_max(p(-5.0, -6.0), p(-1.5, 6.0)), 0.5, color);
            painter.rect_filled(Rect::from_min_max(p(1.5, -6.0), p(5.0, 6.0)), 0.5, color);
        }
        Icon::Trash => {
            painter.line_segment([p(-7.0, -4.5), p(7.0, -4.5)], st);
            painter.line_segment([p(-2.5, -7.0), p(2.5, -7.0)], st);
            painter.add(Shape::line(vec![p(-5.0, -4.5), p(-4.0, 7.0), p(4.0, 7.0), p(5.0, -4.5)], st));
            painter.line_segment([p(-1.5, -1.5), p(-1.5, 4.0)], st);
            painter.line_segment([p(1.5, -1.5), p(1.5, 4.0)], st);
        }
        Icon::Gear => gear(painter, c, s, color),
        Icon::Folder => {
            painter.add(Shape::closed_line(vec![p(-7.0, -5.5), p(-2.0, -5.5), p(0.0, -3.5), p(7.0, -3.5), p(7.0, 6.0), p(-7.0, 6.0)], st));
        }
        Icon::Copy => {
            painter.rect_stroke(Rect::from_min_max(p(-6.0, -3.0), p(3.0, 7.0)), 1.0, st, StrokeKind::Middle);
            painter.add(Shape::line(vec![p(-3.0, -3.0), p(-3.0, -6.5), p(6.5, -6.5), p(6.5, 3.5), p(3.0, 3.5)], st));
        }
        Icon::Search => {
            ring(painter, p(-1.5, -1.5), 4.5 * s, 0.0, TAU, st);
            painter.line_segment([p(2.0, 2.0), p(6.5, 6.5)], Stroke::new(1.8, color));
        }
        Icon::Recheck => {
            ring(painter, c, 5.5 * s, -TAU * 0.2, TAU * 0.65, st);
            let tip = c + vec2((-TAU * 0.2).cos(), (-TAU * 0.2).sin()) * 5.5 * s;
            painter.add(Shape::convex_polygon(vec![tip + vec2(-3.5, -2.0) * s, tip + vec2(1.5, -3.0) * s, tip + vec2(0.5, 2.5) * s], color, Stroke::NONE));
        }
        Icon::Close => {
            painter.line_segment([p(-5.0, -5.0), p(5.0, 5.0)], st);
            painter.line_segment([p(5.0, -5.0), p(-5.0, 5.0)], st);
        }
        Icon::Down | Icon::Up => arrow(painter, &p, icon == Icon::Down, st),
    }
}

fn gear(painter: &Painter, c: Pos2, s: f32, color: Color32) {
    let st = Stroke::new(1.5, color);
    ring(painter, c, 3.0 * s, 0.0, TAU, st);
    for i in 0..8 {
        let a = i as f32 * TAU / 8.0;
        let d = vec2(a.cos(), a.sin());
        painter.line_segment([c + d * 5.0 * s, c + d * 7.5 * s], Stroke::new(2.2, color));
    }

    ring(painter, c, 5.5 * s, 0.0, TAU, st);
}

fn arrow(painter: &Painter, p: &dyn Fn(f32, f32) -> Pos2, down: bool, st: Stroke) {
    let k = match down {
        true => 1.0,
        false => -1.0,
    };
    painter.line_segment([p(0.0, -6.0 * k), p(0.0, 6.0 * k)], st);
    painter.add(Shape::line(vec![p(-4.5, 1.5 * k), p(0.0, 6.0 * k), p(4.5, 1.5 * k)], st));
}

fn hand(resp: Response, enabled: bool) -> Response {
    match enabled {
        true => resp.on_hover_cursor(CursorIcon::PointingHand),
        false => resp,
    }
}

pub fn tool(ui: &mut Ui, th: &Theme, ic: Icon, text: &str, enabled: bool) -> Response {
    let color = match enabled {
        true => th.text,
        false => th.faint,
    };
    let g = galley(ui, text, crate::theme::UI, 450.0, color, Face::Ui);
    let size = vec2(g.size().x + 40.0, 30.0);
    let sense = match enabled {
        true => Sense::click(),
        false => Sense::hover(),
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    if resp.hovered() && enabled {
        let fill = match resp.is_pointer_button_down_on() {
            true => th.line,
            false => th.hover.lerp_to_gamma(th.line, 0.4),
        };
        ui.painter().rect_filled(rect, 4.0, fill);
    }

    icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(15.0)), ic, color);
    ui.painter().galley(pos2(rect.left() + 32.0, rect.center().y - g.size().y / 2.0), g, Color32::PLACEHOLDER);

    hand(resp, enabled)
}

pub fn icon_button(ui: &mut Ui, th: &Theme, ic: Icon, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let color = match resp.hovered() {
        true => th.text,
        false => th.dim,
    };
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, th.hover.lerp_to_gamma(th.line, 0.4));
    }

    icon(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(15.0)), ic, color);

    hand(resp, true).on_hover_text(tip)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Primary,
    Danger,
}

pub fn button(ui: &mut Ui, th: &Theme, text: &str, kind: Kind) -> Response {
    let (fill, fg, line) = match kind {
        Kind::Plain => (th.field, th.text, th.line),
        Kind::Primary => (th.text, th.bg, th.text),
        Kind::Danger => (th.red, th.on_color, th.red),
    };
    let g = galley(ui, text, crate::theme::UI, 500.0, fg, Face::Ui);
    let size = vec2((g.size().x + 28.0).max(84.0), 32.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = match (resp.hovered(), kind) {
        (true, Kind::Plain) => th.hover,
        (true, _) => fill.gamma_multiply(0.88),
        _ => fill,
    };
    ui.painter().rect(rect, 4.0, fill, Stroke::new(1.0, line), StrokeKind::Inside);
    paint(ui.painter(), rect.center(), Align2::CENTER_CENTER, g);

    hand(resp, true)
}

pub fn tab(ui: &mut Ui, th: &Theme, text: &str, count: Option<usize>, active: bool) -> Response {
    let color = match active {
        true => th.text,
        false => th.dim,
    };
    let weight = match active {
        true => 560.0,
        false => 430.0,
    };
    let g = galley(ui, text, crate::theme::UI, weight, color, Face::Ui);
    let n = count.map(|c| galley(ui, &c.to_string(), crate::theme::MONO, 400.0, th.faint, Face::Mono));
    let extra = n.as_ref().map(|n| n.size().x + 6.0).unwrap_or(0.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + extra + 4.0, ui.available_height()), Sense::click());
    let y = rect.center().y;
    let gw = g.size().x;
    paint(ui.painter(), pos2(rect.left() + 2.0, y), Align2::LEFT_CENTER, g);
    if let Some(n) = n {
        paint(ui.painter(), pos2(rect.left() + 2.0 + gw + 6.0, y + 0.5), Align2::LEFT_CENTER, n);
    }

    if active {
        ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom()), 0.0, th.text);
    }

    if resp.hovered() && !active {
        ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom()), 0.0, th.line);
    }

    hand(resp, true)
}

pub fn bar(painter: &Painter, rect: Rect, frac: f32, color: Color32, track: Color32) {
    let r = CornerRadius::same((rect.height() / 2.0) as u8);
    painter.rect_filled(rect, r, track);
    let w = rect.width() * frac.clamp(0.0, 1.0);
    if w > 0.5 {
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(w.max(rect.height()), rect.height())), r, color);
    }
}

pub fn check(ui: &mut Ui, th: &Theme, on: &mut bool, text: &str) -> Response {
    let g = galley(ui, text, crate::theme::UI, 400.0, th.text, Face::Ui);
    let w = match text.is_empty() {
        true => 16.0,
        false => g.size().x + 24.0,
    };
    let (rect, mut resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }

    let bx = Rect::from_center_size(pos2(rect.left() + 8.0, rect.center().y), Vec2::splat(15.0));
    let line = match resp.hovered() {
        true => th.dim,
        false => th.faint,
    };
    match *on {
        true => {
            ui.painter().rect_filled(bx, 3.0, th.blue);
            let m = |x: f32, y: f32| bx.center() + vec2(x, y);
            ui.painter().add(Shape::line(vec![m(-3.8, 0.2), m(-1.0, 3.0), m(4.0, -2.8)], Stroke::new(1.8, th.on_color)));
        }
        false => {
            ui.painter().rect(bx, 3.0, th.field, Stroke::new(1.0, line), StrokeKind::Inside);
        }
    }

    if !text.is_empty() {
        paint(ui.painter(), pos2(rect.left() + 24.0, rect.center().y), Align2::LEFT_CENTER, g);
    }

    hand(resp, true)
}

pub fn menu_item(ui: &mut Ui, th: &Theme, ic: Option<Icon>, text: &str) -> Response {
    let g = galley(ui, text, crate::theme::UI, 400.0, th.text, Face::Ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(210.0, 28.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, th.hover.lerp_to_gamma(th.line, 0.4));
    }

    if let Some(ic) = ic {
        icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), Vec2::splat(13.0)), ic, th.dim);
    }

    paint(ui.painter(), pos2(rect.left() + 32.0, rect.center().y), Align2::LEFT_CENTER, g);

    resp
}

pub fn rule(ui: &Ui, painter: &Painter, y: f32, th: &Theme) {
    let r = ui.max_rect();
    painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, th.line));
}

const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];

pub fn bytes(n: u64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }

    let mut v = n as f64 / 1000.0;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }

    match v < 10.0 {
        true => format!("{v:.2} {}", UNITS[i]),
        false => format!("{v:.1} {}", UNITS[i]),
    }
}

pub fn speed(n: u64) -> String {
    if n == 0 {
        return "0 kB/s".into();
    }

    format!("{}/s", bytes(n))
}

pub fn eta(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        return format!("{d}d {h}h");
    }

    if h > 0 {
        return format!("{h}h {m:02}m");
    }

    if m > 0 {
        return format!("{m}m {s:02}s");
    }

    format!("{s}s")
}

pub fn home_path(p: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let rest = home.as_deref().and_then(|h| p.strip_prefix(h).ok());
    match rest {
        Some(r) if r.as_os_str().is_empty() => "~".into(),
        Some(r) => format!("~/{}", r.display()),
        None => p.display().to_string(),
    }
}

pub fn plural(n: usize, word: &str) -> String {
    match n {
        1 => format!("1 {word}"),
        n => format!("{} {word}s", count(n)),
    }
}

pub fn count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }

        out.push(c);
    }

    out
}

pub fn date(ts: u64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts as i64, 0) {
        chrono::LocalResult::Single(t) => t.format("%b %-d, %Y  %H:%M").to_string(),
        _ => "\u{2014}".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_home() {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(home_path(&home.join("Downloads/iso")), "~/Downloads/iso");
        assert_eq!(home_path(&home), "~");
        assert_eq!(home_path(std::path::Path::new("/srv/data")), "/srv/data");
    }

    #[test]
    fn formats() {
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1_234), "1.23 kB");
        assert_eq!(bytes(794_820_608), "794.8 MB");
        assert_eq!(eta(3725), "1h 02m");
        assert_eq!(eta(59), "59s");
        assert_eq!(count(1532), "1,532");
        assert_eq!(count(12), "12");
    }
}

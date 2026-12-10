use std::sync::Arc;

use egui::epaint::text::{FontData, FontDefinitions, FontFamily, FontTweak, HintingTarget, SmoothHinting, TextFormat, VariationCoords};
use egui::{Color32, Context, CornerRadius, FontId, Stroke, Vec2};
use peerless_core::torrent::Status;

pub const UI: f32 = 13.5;
pub const SMALL: f32 = 12.0;
pub const MONO: f32 = 12.0;

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub chrome: Color32,
    pub bg: Color32,
    pub field: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub line: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub faint: Color32,
    pub blue: Color32,
    pub green: Color32,
    pub amber: Color32,
    pub red: Color32,
    pub violet: Color32,
    pub grey: Color32,
    pub track: Color32,
    pub on_color: Color32,
}

fn hex(s: &str) -> Color32 {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);

    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

impl Theme {
    pub fn light() -> Theme {
        Theme {
            dark: false,
            chrome: hex("ecebe6"),
            bg: hex("fbfbf9"),
            field: hex("ffffff"),
            hover: hex("f2f1ec"),
            selected: hex("e3eaf6"),
            line: hex("d9d7cf"),
            text: hex("1d1d1b"),
            dim: hex("68665f"),
            faint: hex("a19e96"),
            blue: hex("2f6bd6"),
            green: hex("2c8a55"),
            amber: hex("b8761b"),
            red: hex("c23a2c"),
            violet: hex("7657c4"),
            grey: hex("8c8980"),
            track: hex("e4e2db"),
            on_color: hex("ffffff"),
        }
    }

    pub fn dark() -> Theme {
        Theme {
            dark: true,
            chrome: hex("1e1e1c"),
            bg: hex("262624"),
            field: hex("2d2d2a"),
            hover: hex("2e2e2b"),
            selected: hex("2c3546"),
            line: hex("3a3936"),
            text: hex("e9e7e1"),
            dim: hex("a19f97"),
            faint: hex("6d6b64"),
            blue: hex("6b9cf2"),
            green: hex("58b981"),
            amber: hex("dba34a"),
            red: hex("e2685a"),
            violet: hex("a88cf5"),
            grey: hex("8c8980"),
            track: hex("3a3936"),
            on_color: hex("161615"),
        }
    }

    pub fn named(name: &str) -> Theme {
        match name {
            "dark" => Theme::dark(),
            _ => Theme::light(),
        }
    }

    pub fn status(&self, s: Status) -> Color32 {
        match s {
            Status::Downloading => self.blue,
            Status::Seeding => self.green,
            Status::Checking => self.amber,
            Status::Metadata => self.violet,
            Status::Error => self.red,
            Status::Paused => self.grey,
        }
    }

    pub fn apply(&self, ctx: &Context) {
        let mut style = (*ctx.global_style()).clone();
        let v = &mut style.visuals;
        *v = match self.dark {
            true => egui::Visuals::dark(),
            false => egui::Visuals::light(),
        };
        v.panel_fill = self.bg;
        v.window_fill = self.bg;
        v.extreme_bg_color = self.field;
        v.faint_bg_color = self.hover;
        v.window_stroke = Stroke::new(1.0, self.line);
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = CornerRadius::same(5);
        v.window_shadow = egui::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(pick(self.dark, 90, 28)) };
        v.popup_shadow = egui::Shadow { offset: [0, 3], blur: 10, spread: 0, color: Color32::from_black_alpha(pick(self.dark, 80, 22)) };
        v.selection.bg_fill = self.blue.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, self.blue);
        v.hyperlink_color = self.blue;
        v.text_cursor.stroke = Stroke::new(1.5, self.text);
        v.override_text_color = Some(self.text);
        v.text_options.subpixel_binning = false;

        let r = CornerRadius::same(4);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = self.bg;
        w.noninteractive.weak_bg_fill = self.bg;
        w.noninteractive.bg_stroke = Stroke::new(1.0, self.line);
        w.noninteractive.fg_stroke = Stroke::new(1.0, self.dim);
        w.noninteractive.corner_radius = r;
        w.inactive.bg_fill = self.field;
        w.inactive.weak_bg_fill = self.field;
        w.inactive.bg_stroke = Stroke::new(1.0, self.line);
        w.inactive.fg_stroke = Stroke::new(1.0, self.text);
        w.inactive.corner_radius = r;
        w.hovered.bg_fill = self.hover;
        w.hovered.weak_bg_fill = self.hover;
        w.hovered.bg_stroke = Stroke::new(1.0, self.faint);
        w.hovered.fg_stroke = Stroke::new(1.0, self.text);
        w.hovered.corner_radius = r;
        w.hovered.expansion = 0.0;
        w.active.bg_fill = self.hover;
        w.active.weak_bg_fill = self.hover;
        w.active.bg_stroke = Stroke::new(1.0, self.text);
        w.active.fg_stroke = Stroke::new(1.0, self.text);
        w.active.corner_radius = r;
        w.active.expansion = 0.0;
        w.open = w.active;

        let s = &mut style.spacing;
        s.item_spacing = Vec2::new(8.0, 6.0);
        s.button_padding = Vec2::new(10.0, 4.0);
        s.interact_size = Vec2::new(24.0, 26.0);
        s.menu_margin = egui::Margin::same(4);
        s.window_margin = egui::Margin::same(18);
        s.scroll = egui::style::ScrollStyle::thin();
        s.scroll.bar_width = 8.0;
        s.text_edit_width = 260.0;
        s.icon_width = 15.0;
        s.icon_width_inner = 9.0;

        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(UI));
        style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(UI));
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(SMALL));
        style.text_styles.insert(egui::TextStyle::Monospace, FontId::monospace(MONO));
        style.text_styles.insert(egui::TextStyle::Heading, FontId::proportional(16.0));
        style.interaction.selectable_labels = false;
        style.url_in_tooltip = false;
        ctx.set_global_style(style);
    }
}

pub fn pick<T>(on: bool, a: T, b: T) -> T {
    match on {
        true => a,
        false => b,
    }
}

fn crisp() -> FontTweak {
    let smooth = SmoothHinting { light: true, symmetric_rendering: false, preserve_linear_metrics: true };

    FontTweak { hinting: Some(true), hinting_target: HintingTarget::Smooth(smooth), subpixel_binning: Some(false), ..Default::default() }
}

pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.to_string(), Arc::new(FontData::from_static(bytes).tweak(crisp())));
    };
    add(&mut fonts, "plex", include_bytes!("../assets/fonts/IBMPlexSans.ttf"));
    add(&mut fonts, "plex-mono", include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf"));
    add(&mut fonts, "plex-mono-medium", include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf"));

    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "plex".into());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "plex-mono".into());
    let fallback: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.insert(FontFamily::Name("mono-medium".into()), [vec!["plex-mono-medium".to_string()], fallback].concat());

    ctx.set_fonts(fonts);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Ui,
    Mono,
    MonoMedium,
}

pub fn fmt(size: f32, weight: f32, color: Color32, face: Face) -> TextFormat {
    let family = match face {
        Face::Ui => FontFamily::Proportional,
        Face::Mono => FontFamily::Monospace,
        Face::MonoMedium => FontFamily::Name("mono-medium".into()),
    };
    let mut f = TextFormat::simple(FontId::new(size, family), color);
    if face == Face::Ui && weight != 400.0 {
        f.coords = VariationCoords::new([(*b"wght", weight)]);
    }

    f
}

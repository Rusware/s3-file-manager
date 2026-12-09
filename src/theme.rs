//! How the app looks: colours, fonts, icons, and the small widgets every pane shares.

use eframe::egui;
use egui::{Button, Color32, CornerRadius, Margin, RichText, Stroke};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

/// Semantic colours. The egui visuals are built from these, and custom-painted bits read them directly.
pub struct Palette {
    /// Top bar and status bar.
    pub chrome: Color32,
    /// Bucket list.
    pub sidebar: Color32,
    /// Object list, dialogs and menus.
    pub surface: Color32,
    pub border: Color32,
    pub text: Color32,
    /// Secondary text and icons.
    pub muted: Color32,
    /// Buttons at rest, hovered and pressed.
    pub control: [Color32; 3],
    /// Links, folder icons, focus.
    pub accent: Color32,
    /// Selected rows, and the text of selected buttons.
    pub select: Color32,
    pub select_text: Color32,
    pub danger: Color32,
    /// Things that need care before use, like archived objects.
    pub warn: Color32,
    pub success: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// Text colours keep 4.5:1 against the fills they sit on, in both themes.
pub const LIGHT: Palette = Palette {
    chrome: rgb(0xF1F5F9),
    sidebar: rgb(0xF8FAFC),
    surface: rgb(0xFFFFFF),
    border: rgb(0xE2E8F0),
    text: rgb(0x0F172A),
    muted: rgb(0x5A6B85),
    control: [rgb(0xFFFFFF), rgb(0xF1F5F9), rgb(0xE2E8F0)],
    accent: rgb(0x2563EB),
    select: rgb(0xDBEAFE),
    select_text: rgb(0x1D4ED8),
    danger: rgb(0xDC2626),
    warn: rgb(0xB45309),
    success: rgb(0x15803D),
};
pub const DARK: Palette = Palette {
    chrome: rgb(0x0B1220),
    sidebar: rgb(0x0F172A),
    surface: rgb(0x111827),
    border: rgb(0x263244),
    text: rgb(0xE5E7EB),
    muted: rgb(0x94A3B8),
    control: [rgb(0x1E293B), rgb(0x273449), rgb(0x334155)],
    accent: rgb(0x60A5FA),
    select: rgb(0x1E3A5F),
    select_text: rgb(0xBFDBFE),
    danger: rgb(0xF87171),
    warn: rgb(0xFBBF24),
    success: rgb(0x4ADE80),
};
/// Fills of the buttons with white text; the same in both themes.
pub const PRIMARY: Color32 = rgb(0x2563EB);
pub const DESTRUCTIVE: Color32 = rgb(0xDC2626);
/// Height of the text in a table row; `TableStyle::cell_margin` is added around it.
pub const ROW: f32 = 20.0;

pub fn pal(ui: &egui::Ui) -> &'static Palette {
    if ui.visuals().dark_mode { &DARK } else { &LIGHT }
}

fn visuals(p: &Palette, dark: bool) -> egui::Visuals {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let line = Stroke::new(1.0, p.border);
    let shade = Color32::from_black_alpha(if dark { 110 } else { 36 });
    v.panel_fill = p.surface;
    v.window_fill = p.surface;
    v.window_stroke = line;
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = egui::Shadow { offset: [0, 10], blur: 28, spread: 0, color: shade };
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: shade };
    v.text_edit_bg_color = Some(p.control[0]);
    // Progress bar tracks and the like.
    v.extreme_bg_color = p.control[2];
    v.faint_bg_color = p.control[1];
    v.weak_text_color = Some(p.muted);
    v.hyperlink_color = p.accent;
    v.error_fg_color = p.danger;
    v.warn_fg_color = p.warn;
    v.selection.bg_fill = p.select;
    v.selection.stroke = Stroke::new(1.0, p.select_text);
    v.text_cursor.stroke.color = p.accent;
    v.table.striped = false;
    v.table.hovered_row_fill = Some(p.control[1]);
    v.table.selected_row_fill = Some(p.select);
    v.table.header_stroke = line;
    // Column edges show when the pointer is on them; a grid of lines the rest of the time is noise.
    v.table.resize_stroke = Some(Stroke::NONE);
    // Rows are one line of text high; the margin around it is what makes them roomy.
    v.table.cell_margin = Margin::symmetric(8, 5);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = line;
    w.noninteractive.fg_stroke.color = p.text;
    for (state, fill) in
        [(&mut w.inactive, p.control[0]), (&mut w.hovered, p.control[1]), (&mut w.active, p.control[2]), (&mut w.open, p.control[1])]
    {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = line;
        state.fg_stroke = Stroke::new(1.0, p.text);
        state.corner_radius = CornerRadius::same(6);
        // Hovered widgets that grow nudge their neighbours' look; a fill change is feedback enough.
        state.expansion = 0.0;
    }
    // Focus is shown by an accent outline, so keyboard users can see where they are.
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    v
}

/// Font family of headings and other emphasised text.
pub fn bold() -> egui::FontFamily {
    egui::FontFamily::Name("bold".into())
}

/// Inter for text and Lucide for icons, bundled so the app looks the same on every system.
fn fonts() -> egui::FontDefinitions {
    use egui::FontFamily::Proportional;
    let mut defs = egui::FontDefinitions::default();
    let fonts: [(&str, &'static [u8]); 3] = [
        ("inter", include_bytes!("../assets/Inter-Regular.otf")),
        ("inter-semibold", include_bytes!("../assets/Inter-SemiBold.otf")),
        ("lucide", include_bytes!("../assets/lucide.ttf")),
    ];
    for (name, bytes) in fonts {
        let mut data = egui::FontData::from_static(bytes);
        if name == "lucide" {
            // Lucide draws on a 24px grid with 2px strokes: a touch larger reads as the same weight as the text.
            data = data.tweak(egui::FontTweak { scale: 1.1, y_offset_factor: 0.04, ..Default::default() });
        }
        defs.font_data.insert(name.to_owned(), Arc::new(data));
    }
    // Each family: the icons first (Inter has glyphs of its own at the private-use code points Lucide uses, and
    // Lucide has no letters to take over), then its text font, then egui's built-in fonts for everything else.
    let fallback = defs.families.get(&Proportional).cloned().unwrap_or_default();
    let chain = |text: &str| ["lucide".to_owned(), text.to_owned()].into_iter().chain(fallback.iter().cloned()).collect::<Vec<_>>();
    defs.families.insert(bold(), chain("inter-semibold"));
    defs.families.insert(Proportional, chain("inter"));
    defs
}

/// Fonts, colours and spacing, for the light and the dark theme.
pub fn style(ctx: &egui::Context) {
    use egui::{FontFamily::Monospace, FontFamily::Proportional, FontId, TextStyle, Theme};
    ctx.set_fonts(fonts());
    for (theme, palette) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        ctx.style_mut_of(theme, |s| {
            s.visuals = visuals(palette, theme == Theme::Dark);
            s.text_styles = [
                (TextStyle::Small, FontId::new(12.0, Proportional)),
                (TextStyle::Body, FontId::new(13.5, Proportional)),
                (TextStyle::Button, FontId::new(13.5, Proportional)),
                (TextStyle::Heading, FontId::new(18.0, bold())),
                (TextStyle::Monospace, FontId::new(12.5, Monospace)),
            ]
            .into();
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(10.0, 5.0);
            s.spacing.interact_size.y = 28.0;
            s.spacing.menu_margin = Margin::same(6);
        });
    }
}

/// Lucide icon glyphs (lucide-static 1.89). assets/lucide.ttf holds only these, without its letter ligatures
/// (which would otherwise draw over text). After adding one, subset the full font again, e.g. with fonttools:
/// delete its GSUB, GPOS and GDEF tables, then `pyftsubset lucide.ttf --unicodes=<every code point below>`.
pub mod icon {
    pub const ACCOUNT: &str = "\u{E19F}";
    pub const ADD: &str = "\u{E13D}";
    pub const ARCHIVE: &str = "\u{E30D}";
    pub const AUDIO: &str = "\u{E31A}";
    pub const BACK: &str = "\u{E048}";
    pub const BUCKET: &str = "\u{E041}";
    pub const CHECK: &str = "\u{E06C}";
    pub const CHEVRON: &str = "\u{E06F}";
    pub const CHEVRON_DOWN: &str = "\u{E06D}";
    pub const CHEVRON_UP: &str = "\u{E070}";
    pub const CLOSE: &str = "\u{E1B2}";
    pub const CODE: &str = "\u{E0C3}";
    pub const COMMAND: &str = "\u{E09A}";
    pub const COPY: &str = "\u{E09E}";
    pub const CUT: &str = "\u{E14E}";
    pub const DATA: &str = "\u{E326}";
    pub const DELETE: &str = "\u{E18E}";
    pub const DOWN: &str = "\u{E042}";
    pub const DOWNLOAD: &str = "\u{E0B2}";
    pub const EDIT: &str = "\u{E17F}";
    pub const ERROR: &str = "\u{E077}";
    pub const FILE: &str = "\u{E0C0}";
    pub const FOLDER: &str = "\u{E0D7}";
    pub const FOLDER_OPEN: &str = "\u{E247}";
    pub const FORWARD: &str = "\u{E049}";
    pub const HARD_DRIVE: &str = "\u{E0ED}";
    pub const IMAGE: &str = "\u{E31C}";
    pub const IMPORT: &str = "\u{E22F}";
    pub const INFO: &str = "\u{E0F9}";
    pub const KEY: &str = "\u{E4A3}";
    pub const LAYERS: &str = "\u{E529}";
    pub const LINK: &str = "\u{E102}";
    pub const MOON: &str = "\u{E11E}";
    pub const NEW_FOLDER: &str = "\u{E0D9}";
    pub const PASTE: &str = "\u{E3E8}";
    pub const PREVIEW: &str = "\u{E0BA}";
    pub const PUBLIC: &str = "\u{E0E8}";
    pub const REFRESH: &str = "\u{E145}";
    pub const RENAME: &str = "\u{E1F9}";
    pub const RESTORE: &str = "\u{E2CD}";
    pub const RETRY: &str = "\u{E148}";
    pub const SEARCH: &str = "\u{E151}";
    pub const SETTINGS: &str = "\u{E154}";
    pub const SHARE: &str = "\u{E156}";
    pub const SHIELD: &str = "\u{E158}";
    pub const SIZE: &str = "\u{E201}";
    pub const SUN: &str = "\u{E178}";
    pub const TEXT: &str = "\u{E0CC}";
    pub const UP: &str = "\u{E04A}";
    pub const UPLOAD: &str = "\u{E19E}";
    pub const VERSIONS: &str = "\u{E1F5}";
    pub const VIDEO: &str = "\u{E32B}";
    pub const WARNING: &str = "\u{E193}";
}

/// Small heading above a list.
pub fn section(text: &str) -> RichText {
    RichText::new(text).family(bold()).size(11.0).extra_letter_spacing(0.6).weak()
}

/// A keyboard shortcut, shown quietly beside the thing it does.
pub fn kbd(text: &str) -> RichText {
    RichText::new(keys(text)).size(11.5).weak()
}

/// Shortcut text as this system names the keys: on a Mac, Ctrl is ⌘ and Alt is ⌥.
pub fn keys(text: &str) -> String {
    if cfg!(target_os = "macos") { text.replace("Ctrl+", "⌘").replace("Alt+", "⌥") } else { text.to_owned() }
}

/// Buttons added to `ui` from here on are flat until hovered: a toolbar of outlined buttons is noise.
pub fn flat(ui: &mut egui::Ui) {
    let rest = &mut ui.visuals_mut().widgets.inactive;
    rest.weak_bg_fill = Color32::TRANSPARENT;
    rest.bg_stroke = Stroke::NONE;
}

/// An icon-only button; the tooltip is its label.
pub fn icon_button(ui: &mut egui::Ui, glyph: &str, tip: &str) -> egui::Response {
    ui.add(Button::new(glyph).frame_when_inactive(false)).on_hover_text(keys(tip))
}

/// The one button of a toolbar or dialog that stands out: white text on `fill`.
pub fn filled(ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, darken) in [(&mut w.inactive, 0.0), (&mut w.hovered, 0.12), (&mut w.active, 0.24)] {
            state.weak_bg_fill = fill.lerp_to_gamma(Color32::BLACK, darken);
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke.color = Color32::WHITE;
        }
        ui.button(text)
    })
    .inner
}

/// A small tinted label for an enumerated value, like a storage class.
pub fn chip(ui: &mut egui::Ui, text: &str, tone: Color32) -> egui::Response {
    let frame = egui::Frame::new().fill(tone.gamma_multiply(0.15)).corner_radius(4).inner_margin(Margin::symmetric(6, 0));
    frame.show(ui, |ui| ui.label(RichText::new(text).size(11.0).color(tone))).response
}

/// What a pane shows in place of content: what is (not) here, and what to do about it.
pub fn empty_state(ui: &mut egui::Ui, glyph: &str, title: &str, hint: &str) {
    let p = pal(ui);
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.22).max(8.0));
        let (badge, _) = ui.allocate_exact_size(egui::vec2(72.0, 72.0), egui::Sense::hover());
        ui.painter().circle_filled(badge.center(), 36.0, p.control[1]);
        ui.painter().text(badge.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(28.0), p.muted);
        ui.add_space(4.0);
        ui.label(RichText::new(title).family(bold()).size(16.0));
        ui.add(egui::Label::new(RichText::new(hint).weak()).wrap());
        ui.add_space(6.0);
    });
}

/// Placeholder rows while a folder loads: the shape of what is coming, not a lone spinner.
pub fn skeleton(ui: &mut egui::Ui) {
    let (fill, area) = (pal(ui).control[2], ui.available_rect_before_wrap());
    for (i, share) in [0.34, 0.22, 0.28, 0.18, 0.31, 0.24, 0.20, 0.27].into_iter().enumerate() {
        let y = area.top() + 16.0 + i as f32 * (ROW + 10.0);
        let bar = |x: f32, width: f32| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width, 10.0));
        ui.painter().rect_filled(bar(area.left() + 8.0, share * area.width()), 5, fill);
        ui.painter().rect_filled(bar(area.right() - 330.0, 60.0), 5, fill);
        ui.painter().rect_filled(bar(area.right() - 230.0, 120.0), 5, fill);
    }
}

/// The icon for a file, from its extension: a list scans faster when kinds differ in shape.
pub fn file_icon(name: &str) -> &'static str {
    match extension(name).as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "tif" | "tiff" | "heic" => icon::IMAGE,
        "zip" | "gz" | "tgz" | "tar" | "7z" | "rar" | "bz2" | "xz" | "zst" | "bak" => icon::ARCHIVE,
        "js" | "ts" | "json" | "html" | "htm" | "css" | "xml" | "yaml" | "yml" | "py" | "rs" | "cs" | "sh" | "sql" | "map" => icon::CODE,
        "mp4" | "mov" | "mkv" | "avi" | "webm" => icon::VIDEO,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => icon::AUDIO,
        "csv" | "tsv" | "xls" | "xlsx" | "parquet" => icon::DATA,
        "txt" | "md" | "log" | "doc" | "docx" | "rtf" | "pdf" => icon::TEXT,
        _ => icon::FILE,
    }
}

/// The lower-case extension of a file name, or "" when it has none.
pub fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default()
}

/// How dates show in lists.
#[derive(Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum Dates {
    /// "3 hours ago", and a plain date past a week.
    #[default]
    Relative,
    Local,
    Utc,
}

fn local_offset() -> time::UtcOffset {
    // Asked once, at the first date shown: a time-zone change while running is not picked up.
    static OFFSET: OnceLock<time::UtcOffset> = OnceLock::new();
    *OFFSET.get_or_init(|| time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC))
}

/// `secs` (since 1970, UTC) as `2026-12-01 10:43`, in local time or UTC.
pub fn date(secs: i64, utc: bool) -> String {
    let Ok(at) = time::OffsetDateTime::from_unix_timestamp(secs) else { return String::new() };
    let at = if utc { at } else { at.to_offset(local_offset()) };
    at.format(time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]")).unwrap_or_default()
}

/// A date for a list, in the chosen style. `now` is seconds since 1970.
pub fn list_date(secs: i64, style: Dates, now: i64) -> String {
    if secs == 0 {
        return String::new();
    }
    match style {
        Dates::Utc => date(secs, true),
        Dates::Local => date(secs, false),
        Dates::Relative => {
            let ago = now.saturating_sub(secs);
            match ago {
                ..60 => "just now".into(),
                60..3600 => format!("{} min ago", ago / 60),
                3600..86_400 => plural(ago / 3600, "hour"),
                86_400..172_800 => "yesterday".into(),
                172_800..604_800 => plural(ago / 86_400, "day"),
                // A timestamp too far out to format gives "", so slice with care.
                _ => date(secs, false).get(..10).unwrap_or_default().to_owned(),
            }
        }
    }
}

fn plural(n: i64, unit: &str) -> String {
    if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") }
}

/// The full date for a tooltip: local time, then UTC.
pub fn date_tip(secs: i64) -> String {
    format!("{} local\n{} UTC", date(secs, false), date(secs, true))
}

/// A modal with a confirm and a Cancel button. `Some(true)` on confirm, `Some(false)` on cancel or Escape.
/// Enter confirms too, unless the dialog is `destructive`.
pub fn modal(ctx: &egui::Context, title: &str, ok: &str, destructive: bool, body: impl FnOnce(&mut egui::Ui)) -> Option<bool> {
    let mut result = None;
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(20);
    let shown = egui::Modal::new(egui::Id::unique("dialog")).frame(frame).show(ctx, |ui| {
        ui.heading(title);
        ui.add_space(8.0);
        body(ui);
        ui.add_space(14.0);
        egui::Sides::new().show(
            ui,
            |_| {},
            |ui| {
                if !ok.is_empty() && filled(ui, ok, if destructive { DESTRUCTIVE } else { PRIMARY }).clicked() {
                    result = Some(true);
                }
                if ui.button(if ok.is_empty() { "Close" } else { "Cancel" }).clicked() {
                    result = Some(false);
                }
            },
        );
        if !ok.is_empty() && !destructive && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            result = Some(true);
        }
    });
    if result.is_none() && shown.should_close() {
        result = Some(false);
    }
    result
}

/// The body of a confirmation: a short paragraph that wraps instead of stretching the dialog.
pub fn confirm_text(ui: &mut egui::Ui, text: &str) {
    ui.set_max_width(400.0);
    ui.label(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_show_kind_and_a_readable_date() {
        assert_eq!(file_icon("backups/db.TAR.GZ"), icon::ARCHIVE, "the last extension decides, whatever its case");
        assert_eq!(file_icon("Makefile"), icon::FILE);
        let at = 1_764_585_801; // 2025-12-01 10:43:21 UTC
        assert_eq!(date(at, true), "2025-12-01 10:43");
        assert_eq!(list_date(at, Dates::Relative, at + 30), "just now");
        assert_eq!(list_date(at, Dates::Relative, at + 3 * 3600), "3 hours ago");
        assert_eq!(list_date(at, Dates::Relative, at + 90_000), "yesterday");
        assert_eq!(list_date(at, Dates::Relative, at + 3 * 86_400), "3 days ago");
        assert_eq!(list_date(at, Dates::Relative, at + 30 * 86_400).len(), 10, "a plain date past a week");
        assert_eq!(list_date(0, Dates::Utc, at), "", "folders have no date");
        assert_eq!(list_date(i64::MIN + 1, Dates::Relative, at), "", "an impossible date shows nothing rather than crashing");
    }
}

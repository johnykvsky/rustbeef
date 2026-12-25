//! Colors for light and dark mode, and fonts.

use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};

use egui::epaint::text::{FallbackRequest, FontProvider};
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Theme, ThemePreference};
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};

use crate::system_theme;

pub struct Palette {
    /// Behind the buttons.
    pub panel: Color32,
    /// Behind the playlist.
    pub list: Color32,
    pub line: Color32,
    pub text: Color32,
    pub weak: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub track: Color32,
    pub playing: Color32,
    pub selected: Color32,
    pub hovered: Color32,
    pub warning: Color32,
}

const LIGHT: Palette = Palette {
    panel: Color32::from_rgb(0xf3, 0xf3, 0xf2),
    list: Color32::WHITE,
    line: Color32::from_rgb(0xd6, 0xd6, 0xd6),
    text: Color32::from_rgb(0x24, 0x24, 0x24),
    weak: Color32::from_rgb(0x69, 0x69, 0x69),
    accent: Color32::from_rgb(0x24, 0x67, 0xab),
    on_accent: Color32::WHITE,
    track: Color32::from_rgb(0xd6, 0xd6, 0xd6),
    playing: Color32::from_rgb(0xe9, 0xf2, 0xfa),
    selected: Color32::from_rgb(0xd5, 0xe3, 0xf4),
    hovered: Color32::from_rgb(0xf5, 0xf6, 0xf8),
    warning: Color32::from_rgb(0xa6, 0x4b, 0x00),
};

const DARK: Palette = Palette {
    panel: Color32::from_rgb(0x27, 0x28, 0x2b),
    list: Color32::from_rgb(0x1d, 0x1e, 0x20),
    line: Color32::from_rgb(0x3a, 0x3b, 0x3f),
    text: Color32::from_rgb(0xe6, 0xe6, 0xe6),
    weak: Color32::from_rgb(0x9d, 0x9d, 0xa0),
    accent: Color32::from_rgb(0x6c, 0xb0, 0xf0),
    on_accent: Color32::from_rgb(0x18, 0x1a, 0x1c),
    track: Color32::from_rgb(0x3d, 0x3e, 0x42),
    playing: Color32::from_rgb(0x25, 0x30, 0x3c),
    selected: Color32::from_rgb(0x2c, 0x4a, 0x66),
    hovered: Color32::from_rgb(0x25, 0x26, 0x29),
    warning: Color32::from_rgb(0xf0, 0xa8, 0x5c),
};

pub fn palette(ui: &egui::Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// For icons only: text fonts can have letters of their own at the places of the icons.
pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

/// The same, but filled.
pub fn filled(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("filled icons".into()))
}

/// An icon and a word, for a button.
pub fn icon_and_text(icon: &str, text: &str, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let format = |font| TextFormat {
        valign: Align::Center,
        ..TextFormat::simple(font, color)
    };
    job.append(icon, 0.0, format(icons(15.0)));
    job.append(text, 7.0, format(FontId::proportional(14.0)));
    job
}

/// egui is not told about the desktop's theme on Linux, so we look ourselves.
pub fn follow_desktop(ctx: &egui::Context) {
    ctx.set_theme(match system_theme::current() {
        Some(theme) => theme.into(),
        None => ThemePreference::System,
    });
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.add_font_provider(system_fonts());
    for (theme, p) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        let mut v = match theme {
            Theme::Light => egui::Visuals::light(),
            Theme::Dark => egui::Visuals::dark(),
        };
        v.panel_fill = p.panel;
        v.window_fill = p.panel;
        v.window_stroke = Stroke::new(1.0, p.line);
        v.extreme_bg_color = p.list;
        v.override_text_color = Some(p.text);
        v.weak_text_color = Some(p.weak);
        v.selection.bg_fill = p.selected;
        v.selection.stroke = Stroke::new(1.0, p.accent);
        v.widgets.noninteractive.bg_stroke.color = p.line;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.line);
        for widget in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            widget.corner_radius = CornerRadius::same(5);
            widget.expansion = 0.0;
        }
        ctx.set_visuals_of(theme, v);
    }
    ctx.all_styles_mut(|style| {
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 28.0;
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        for (name, size) in [
            (TextStyle::Body, 14.0),
            (TextStyle::Button, 14.0),
            (TextStyle::Small, 12.0),
        ] {
            style.text_styles.insert(name, FontId::proportional(size));
        }
        style.text_styles.insert(TextStyle::Heading, bold(16.0));
    });
}

/// The fonts of the usual desktops, or else what the system has. Ask for both weights at once.
fn fonts() -> FontDefinitions {
    let family = "Adwaita Sans,Noto Sans,Cantarell,Inter,sans-serif";
    let (regular, heavy) = (ask(family), ask(&format!("{family}:bold")));
    let (regular, heavy) = (regular.and_then(font_file), heavy.and_then(font_file));

    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let mut bold = fallback.clone();
    if let Some(font) = regular {
        fonts
            .font_data
            .insert("regular".into(), Arc::new(font.data));
        let family = fonts.families.get_mut(&FontFamily::Proportional).unwrap();
        family.insert(0, "regular".into());
        bold.insert(0, "regular".into());
    }
    if let Some(mut font) = heavy {
        // One file for all weights.
        if font.variable {
            font.data.tweak.coords.push("wght", 700.0);
        }
        fonts.font_data.insert("bold".into(), Arc::new(font.data));
        bold.insert(0, "bold".into());
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold);
    for (name, variant) in [
        ("icons", egui_phosphor::Variant::Regular),
        ("filled icons", egui_phosphor::Variant::Fill),
    ] {
        let data = FontData::from_static(variant.font_bytes());
        fonts.font_data.insert(name.into(), Arc::new(data));
        fonts
            .families
            .insert(FontFamily::Name(name.into()), vec![name.into()]);
    }
    fonts
}

/// Finds characters that our fonts lack, such as Chinese, in the fonts of the system. Listing
/// those is slow and rarely needed, so it starts with the first such character.
fn system_fonts() -> Arc<dyn FontProvider> {
    let fonts = OnceLock::new();
    Arc::new(move |request: &FallbackRequest<'_>| {
        fonts
            .get_or_init(egui_system_font_provider::SystemFontProvider::new)
            .font_for(request)
    })
}

struct Font {
    data: FontData,
    variable: bool,
}

fn ask(pattern: &str) -> Option<Child> {
    let mut command = Command::new("fc-match");
    command.args(["-f", "%{index}\n%{variable}\n%{file}", pattern]);
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn font_file(answer: Child) -> Option<Font> {
    let answer = String::from_utf8(answer.wait_with_output().ok()?.stdout).ok()?;
    let mut lines = answer.lines();
    // The upper half names an instance of a variable font, such as its bold one.
    let index = lines.next()?.parse::<u32>().ok()?;
    let variable = lines.next()? == "True" || index >> 16 != 0;
    let mut data = FontData::from_owned(std::fs::read(lines.next()?).ok()?);
    data.index = index & 0xffff;
    Some(Font { data, variable })
}

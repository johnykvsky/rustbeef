//! Small things to draw and click.

use std::time::Duration;

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Response, Sense, Ui, WidgetInfo};
use egui::{Role, pos2, vec2};
use rustbeef_core::{Item, Signal};

use crate::theme::{Palette, palette};

/// One line, cut off with "…" if it is too long. Returns its width.
pub fn text(ui: &Ui, rect: Rect, align: Align2, text: &str, font: FontId, color: Color32) -> f32 {
    // Tags can contain anything.
    let mut job = LayoutJob::simple_singleline(text.replace(['\n', '\r'], " "), font, color);
    job.wrap = TextWrapping::truncate_at_width(rect.width().max(0.0));
    let galley = ui.painter().layout_job(job);
    let at = align.align_size_within_rect(galley.size(), rect).min;
    let width = galley.size().x;
    ui.painter().galley(at, galley, color);
    width
}

/// An icon to click. The name is shown when the mouse rests on it.
pub fn icon_button(
    ui: &Ui,
    center: Pos2,
    icon: &str,
    font: FontId,
    color: Color32,
    name: &str,
) -> Response {
    let rect = Rect::from_center_size(center, vec2(34.0, 34.0));
    let response = ui.interact(rect, ui.scope_id().with(name), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let p = palette(ui);
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, 6.0, p.track.gamma_multiply(0.6));
    }
    ui.painter()
        .text(center, Align2::CENTER_CENTER, icon, font, color);
    response.on_hover_text(name)
}

/// A bar that is filled up to `value`, from 0 to 1. Clicking or dragging gives a new value.
pub fn bar(ui: &Ui, rect: Rect, value: f32, enabled: bool, name: &str) -> (Response, Option<f32>) {
    let p: &Palette = palette(ui);
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    // Easier to hit than it is to see.
    let target = rect.expand2(vec2(6.0, 9.0));
    let response = ui.interact(target, ui.scope_id().with(name), sense);
    let new = (response.is_pointer_button_down_on() || response.clicked() || response.dragged())
        .then(|| response.interact_pointer_pos())
        .flatten()
        .map(|pos| ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
    let value = new.unwrap_or(value).clamp(0.0, 1.0);
    response.widget_info(|| WidgetInfo::slider(enabled, f64::from(value), name));

    let painter = ui.painter();
    let line = Rect::from_center_size(rect.center(), vec2(rect.width(), 5.0));
    painter.rect_filled(line, 2.5, p.track);
    if enabled && value > 0.0 {
        let x = line.left() + line.width() * value;
        painter.rect_filled(line.with_max_x(x), 2.5, p.accent);
    }
    if enabled && (response.hovered() || response.dragged()) {
        let x = line.left() + line.width() * value;
        painter.circle_filled(pos2(x, line.center().y), 6.5, p.accent);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    (response, new)
}

pub fn time(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// "Artist - Title", or what there is of it.
pub fn name(item: &Item) -> String {
    if item.artist.is_empty() {
        item.title.clone()
    } else {
        format!("{} - {}", item.artist, item.title)
    }
}

/// "FLAC, 44.1 kHz, 16 bit, 894 kbps"
pub fn format_of(item: &Item) -> String {
    let info = &item.info;
    let mut parts = vec![info.codec.clone()];
    if info.sample_rate > 0 {
        parts.push(format!("{} kHz", f64::from(info.sample_rate) / 1000.0));
    }
    parts.extend(info.bits.map(|bits| format!("{bits} bit")));
    match info.channels {
        0 | 2 => {}
        1 => parts.push("mono".into()),
        n => parts.push(format!("{n} channels")),
    }
    parts.extend(info.kbps.map(|kbps| format!("{kbps} kbps")));
    parts.retain(|part| !part.is_empty());
    parts.join(", ")
}

fn khz(rate: u32) -> String {
    format!("{} kHz", f64::from(rate) / 1000.0)
}

/// What happens to the sound on its way out: in short, and explained.
pub fn path_of(signal: &Signal, volume: f32) -> (String, String) {
    let mut changes = Vec::new();
    let mut lines = Vec::new();
    let mut change = |short: String, long: String| {
        changes.push(short);
        lines.push(long);
    };
    if signal.converted() {
        let rate = khz(signal.output_rate);
        let why = if signal.exclusive {
            format!("The device does not offer {}.", khz(signal.source_rate))
        } else {
            "The sound server of the desktop runs at this rate.".into()
        };
        change(
            format!("converted to {rate}"),
            format!("Converted to {rate}. {why}"),
        );
    }
    if signal.mixed_down {
        change(
            "mixed to stereo".into(),
            "More than two channels are mixed to stereo.".into(),
        );
    }
    if signal.gain_changed {
        change(
            "ReplayGain".into(),
            "The loudness is evened out (ReplayGain).".into(),
        );
    }
    if signal.volume_changed {
        let volume = format!("volume {:.0} %", volume * 100.0);
        let long = format!("The {volume} of rustbeef is applied. At 100 % it changes nothing.");
        change(volume, long);
    }
    if signal.bits_reduced() {
        let bits = signal.output_bits.unwrap_or(24).min(24);
        change(format!("{bits} bit"), format!("Reduced to {bits} bit."));
    }
    let bits = signal.source_bits.map(|bits| format!(" / {bits} bit"));
    let source = khz(signal.source_rate) + &bits.unwrap_or_default();
    let to = if signal.exclusive { "device" } else { "system" };
    let mut short = format!("{source} » {to}");
    if signal.bit_perfect() {
        short = format!("Bit-perfect: {short}");
        lines.push("The device gets exactly the numbers that are in the file.".into());
    } else if !changes.is_empty() {
        short = format!("{short}, {}", changes.join(", "));
    } else {
        // Nobody expects it of a lossy file.
        if !signal.exclusive && signal.source_bits.is_some() {
            short += ", not bit-perfect";
        }
        lines.push("rustbeef changes nothing.".into());
    }
    if !signal.exclusive {
        lines.push(
            "The sound server mixes it with other programs, and may change it once more.\n\
             Menu > Sound output has devices that can be used directly."
                .into(),
        );
    }
    (short, lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_perfect_only_if_nothing_is_changed() {
        let cd = Signal {
            source_rate: 44_100,
            source_bits: Some(16),
            output_rate: 44_100,
            output_bits: Some(32),
            exclusive: true,
            ..Default::default()
        };
        let short = |signal: Signal| path_of(&signal, 0.3).0;
        assert_eq!(short(cd), "Bit-perfect: 44.1 kHz / 16 bit » device");
        let shared = Signal {
            exclusive: false,
            output_rate: 48_000,
            output_bits: None,
            ..cd
        };
        assert_eq!(
            short(shared),
            "44.1 kHz / 16 bit » system, converted to 48 kHz"
        );
        let same_rate = Signal {
            output_rate: 44_100,
            ..shared
        };
        assert_eq!(
            short(same_rate),
            "44.1 kHz / 16 bit » system, not bit-perfect"
        );
        let changed = Signal {
            volume_changed: true,
            gain_changed: true,
            ..cd
        };
        assert_eq!(
            short(changed),
            "44.1 kHz / 16 bit » device, ReplayGain, volume 30 %"
        );
        let lossy = Signal {
            source_bits: None,
            ..cd
        };
        assert_eq!(short(lossy), "44.1 kHz » device");
        let lossy = Signal {
            source_bits: None,
            ..same_rate
        };
        assert_eq!(short(lossy), "44.1 kHz » system");
        let cut = Signal {
            source_bits: Some(24),
            output_bits: Some(16),
            ..cd
        };
        assert_eq!(short(cut), "44.1 kHz / 24 bit » device, 16 bit");
        // We calculate with 24.
        let float = Signal {
            source_bits: Some(32),
            ..cd
        };
        assert_eq!(short(float), "44.1 kHz / 32 bit » device, 24 bit");
    }
}

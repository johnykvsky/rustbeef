//! The window.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{
    Align2, CentralPanel, FontId, Frame, Id, Key, Margin, Modifiers, Panel, Rect, RichText,
};
use egui::{Event, Role, Sense, TextEdit, Ui, ViewportCommand, WidgetInfo, pos2, vec2};
use egui_phosphor::{fill, regular as icon};
use rustbeef_core::{Column, Controller, PlayState, Repeat, ReplayGainMode};

use crate::background::{Background, Job};
use crate::list::{Clicked, Table};
use crate::selection::Selection;
use crate::theme::{self, bold, filled, icons, palette};
use crate::widgets::{bar, format_of, icon_button, name, path_of, text, time};

const SEEK_STEP: Duration = Duration::from_secs(5);
const VOLUME_STEP: f32 = 0.05;
/// After a jump the player needs a moment to report the new position.
const JUMP_TIME: Duration = Duration::from_millis(200);

const SHORTCUTS: [(&str, &str); 16] = [
    ("Space", "Play or pause"),
    ("Enter, double click", "Play the selected track"),
    ("Ctrl + Left / Right", "Previous / next track"),
    ("Left / Right", "5 seconds back / forward"),
    ("Ctrl + Up / Down", "Volume"),
    ("Up / Down, Page, Home, End", "Select a track"),
    ("Shift or Ctrl + click", "Select several"),
    ("Shift + Up / Down", "Select more or fewer"),
    ("Ctrl + A", "Select all"),
    ("Alt + Up / Down, or drag", "Move the selected tracks"),
    ("Delete", "Remove from the playlist"),
    ("Ctrl + F", "Find (Enter plays the first, Esc ends)"),
    ("Ctrl + O", "Add files"),
    ("Ctrl + S", "Save the playlist"),
    ("Esc", "Hide the window in the system tray"),
    ("Ctrl + Q", "Quit"),
];

enum Dialog {
    /// Replace the playlist by this one?
    Load(PathBuf),
    Clear,
    Problems(Vec<String>),
    Shortcuts,
}

/// The file dialogs of the desktop.
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Files,
    Folder,
    Playlist,
    SaveAs,
}

pub struct App {
    background: Arc<Background>,
    query: String,
    /// The rows in sight, and what they were made from.
    rows: Vec<usize>,
    ids: Vec<u64>,
    rows_of: Option<(u64, String)>,
    selection: Selection,
    /// By what the list is sorted, as long as nobody has changed it since.
    sorted: Option<(Column, bool, u64)>,
    reveal: Option<u64>,
    playing_seen: bool,
    rows_per_page: usize,
    playing: Option<u64>,
    /// Tracks are being dragged to another place.
    moving: bool,
    dragged_to: Option<f32>,
    jumped: Option<(Duration, Instant)>,
    dialog: Option<Dialog>,
    /// Its default button still has to get the focus, so that Enter presses it.
    dialog_is_new: bool,
    picked: (Sender<Option<Job>>, Receiver<Option<Job>>),
    picking: bool,
    title: String,
    /// Something in the window had the focus, as egui takes it away on Escape before we look.
    had_focus: bool,
}

impl App {
    pub fn new(background: Arc<Background>, ctx: &egui::Context) -> Self {
        theme::install(ctx);
        Self {
            background,
            query: String::new(),
            rows: Vec::new(),
            ids: Vec::new(),
            rows_of: None,
            selection: Selection::default(),
            sorted: None,
            reveal: None,
            playing_seen: true,
            rows_per_page: 10,
            playing: None,
            moving: false,
            dragged_to: None,
            jumped: None,
            dialog: None,
            dialog_is_new: false,
            picked: channel(),
            picking: false,
            title: String::new(),
            had_focus: false,
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let background = self.background.clone();
        self.receive(ui);
        let mut controller = background.controller();
        self.follow(&mut controller, ui);
        self.keys(&mut controller, ui);

        let p = palette(ui);
        let frame = Frame::new().fill(p.panel);
        Panel::top("toolbar")
            .exact_size(45.0)
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                self.toolbar(&mut controller, ui);
            });
        Panel::bottom("status")
            .exact_size(31.0)
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                self.status_bar(&controller, ui);
            });
        Panel::bottom("player")
            .exact_size(104.0)
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                self.player(&mut controller, ui);
            });
        CentralPanel::default()
            .frame(Frame::new().fill(p.list))
            .show(ui, |ui| {
                self.list(&mut controller, ui);
            });
        self.dialogs(&mut controller, ui);
        self.had_focus = ui.memory(|m| m.focused().is_some());

        if controller.status().state == PlayState::Playing {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
    }

    /// Files from dialogs and drops, and calls from other starts of the program.
    fn receive(&mut self, ui: &Ui) {
        while let Ok(job) = self.picked.1.try_recv() {
            self.picking = false;
            match job {
                Some(Job::Load(path))
                    if !self.background.controller().playlist().items().is_empty() =>
                {
                    self.open(Dialog::Load(path));
                }
                Some(job) => self.background.send(job),
                None => {}
            }
        }
        let dropped = ui.input(|i| i.raw.dropped_files.clone());
        let paths: Vec<PathBuf> = dropped.iter().map(|file| file.path().to_owned()).collect();
        if !paths.is_empty() {
            self.background.send(Job::Add { paths, play: false });
        }
    }

    /// The rows must fit the playlist whenever they are used, also after a change by a key.
    fn refresh_rows(&mut self, controller: &Controller) {
        let playlist = controller.playlist();
        let now = (playlist.revision(), self.query.trim().to_owned());
        if self.rows_of.as_ref() != Some(&now) {
            self.rows = playlist.find(&now.1);
            self.ids = self.rows.iter().map(|&i| playlist.items()[i].id).collect();
            self.selection.keep(&self.ids);
            self.rows_of = Some(now);
        }
    }

    /// Adapts to what has changed since the last time.
    fn follow(&mut self, controller: &mut Controller, ui: &Ui) {
        self.refresh_rows(controller);
        let playlist = controller.playlist();
        self.sorted = self.sorted.filter(|sorted| sorted.2 == playlist.revision());

        let playing = controller.playing();
        let id = playing.map(|item| item.id);
        if self.playing != id {
            // Only if the user has not scrolled somewhere else.
            if self.playing.is_none() || self.playing_seen {
                self.reveal = id;
            }
            self.playing = id;
            self.jumped = None;
            self.dragged_to = None;
        }
        let title = playing.map_or("rustbeef".into(), name);
        if self.title != title {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn keys(&mut self, controller: &mut Controller, ui: &Ui) {
        if self.dialog.is_some() || egui::Popup::is_any_open(ui.ctx()) {
            return;
        }
        let pressed = |modifiers: Modifiers, key: Key| {
            // Exactly these modifiers, so that Shift+Down is not also Down.
            ui.input_mut(|i| i.modifiers.matches_exact(modifiers) && i.consume_key(modifiers, key))
        };
        // Not again and again while it is held down.
        let pressed_once = |key: Key| {
            let is_new = |event: &Event| match event {
                Event::Key { key: k, repeat, .. } => *k == key && !repeat,
                _ => false,
            };
            let is_new = ui.input(|i| i.events.iter().any(is_new));
            pressed(Modifiers::NONE, key) && is_new
        };
        const NONE: Modifiers = Modifiers::NONE;
        const CTRL: Modifiers = Modifiers::COMMAND;
        if pressed(CTRL, Key::F) {
            ui.memory_mut(|m| m.request_focus(find_id()));
        }
        if pressed(CTRL, Key::O) {
            self.pick(Pick::Files, ui);
        }
        if pressed(CTRL, Key::S) && !controller.playlist().items().is_empty() {
            self.pick(Pick::SaveAs, ui);
        }
        if pressed(CTRL, Key::Q) {
            self.background.quit();
        }
        // Everything else could be meant for the field or button that has the focus.
        if ui.memory(|m| m.focused().is_some()) {
            return;
        }

        if pressed_once(Key::Space) {
            controller.toggle();
        }
        if pressed(CTRL, Key::ArrowLeft) {
            controller.previous();
        }
        if pressed(CTRL, Key::ArrowRight) {
            controller.next();
        }
        let position = self.position(controller);
        if pressed(NONE, Key::ArrowLeft) {
            self.jump(controller, position.saturating_sub(SEEK_STEP));
        }
        if pressed(NONE, Key::ArrowRight) {
            self.jump(controller, position + SEEK_STEP);
        }
        if pressed(CTRL, Key::ArrowUp) {
            controller.set_volume(controller.volume() + VOLUME_STEP);
        }
        if pressed(CTRL, Key::ArrowDown) {
            controller.set_volume(controller.volume() - VOLUME_STEP);
        }

        let page = self.rows_per_page.max(2) as isize - 1;
        for (key, by) in [
            (Key::ArrowUp, -1),
            (Key::ArrowDown, 1),
            (Key::PageUp, -page),
            (Key::PageDown, page),
            (Key::Home, isize::MIN),
            (Key::End, isize::MAX),
        ] {
            for (modifiers, shift) in [(NONE, false), (Modifiers::SHIFT, true)] {
                if pressed(modifiers, key) {
                    self.selection.step(by, shift, &self.ids);
                    self.reveal = self.selection.cursor();
                }
            }
        }
        for (key, down) in [(Key::ArrowUp, false), (Key::ArrowDown, true)] {
            if pressed(Modifiers::ALT, key) && self.can_move() {
                let is_selected = |id: &u64| self.selection.contains(*id);
                let to = if down {
                    // Behind the one that follows the last.
                    self.ids.iter().rposition(is_selected).map(|i| i + 2)
                } else {
                    self.ids
                        .iter()
                        .position(is_selected)
                        .map(|i| i.saturating_sub(1))
                };
                if let Some(to) = to {
                    controller.move_to(self.selection.ids(), to);
                    self.reveal = self.selection.cursor();
                }
            }
        }
        if pressed(CTRL, Key::A) {
            self.selection.select_all(&self.ids);
        }
        if pressed(NONE, Key::Delete) {
            self.remove(controller);
        }
        if pressed_once(Key::Enter)
            && let Some(id) = self.selection.cursor()
        {
            controller.play(id);
        }
        if pressed(NONE, Key::Escape) && !std::mem::take(&mut self.moving) {
            // One thing after the other.
            if self.query.is_empty() && !self.had_focus {
                self.background.hide_window();
            }
            self.query.clear();
        }
    }

    fn toolbar(&mut self, controller: &mut Controller, ui: &mut Ui) {
        let p = palette(ui);
        let area = ui.max_rect();
        ui.painter()
            .hline(area.x_range(), area.bottom() - 0.5, (1.0, p.line));
        let area = area.shrink2(vec2(8.0, 0.0)).with_max_y(area.bottom() - 1.0);
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
            ui.horizontal_centered(|ui| {
                for (icon, name, pick) in [
                    (icon::PLUS, "Add files", Pick::Files),
                    (icon::FOLDER, "Add folder", Pick::Folder),
                ] {
                    let button = egui::Button::new(theme::icon_and_text(icon, name, p.text))
                        .frame_when_inactive(false);
                    let response = ui.add(button);
                    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
                    if response.clicked() {
                        self.pick(pick, ui);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let menu = egui::Button::new(RichText::new(icon::LIST).font(icons(18.0)))
                        .frame_when_inactive(false);
                    let (menu, _) = egui::containers::menu::MenuButton::from_button(menu)
                        .ui(ui, |ui| self.menu(controller, ui));
                    menu.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Menu"));
                    self.find_field(controller, ui);
                });
            });
        });
    }

    fn find_field(&mut self, controller: &mut Controller, ui: &mut Ui) {
        let p = palette(ui);
        let width = ui.available_width().min(250.0);
        let response = ui.add(
            TextEdit::singleline(&mut self.query)
                .id(find_id())
                .hint_text(RichText::new("Find in playlist").color(p.weak))
                .margin(Margin {
                    left: 30,
                    right: 26,
                    top: 6,
                    bottom: 6,
                })
                .desired_width(width),
        );
        response.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Find in playlist"));
        let icon_at = pos2(response.rect.left() + 16.0, response.rect.center().y);
        let font = icons(15.0);
        ui.painter().text(
            icon_at,
            Align2::CENTER_CENTER,
            icon::MAGNIFYING_GLASS,
            font.clone(),
            p.weak,
        );
        if !self.query.is_empty() {
            let at = pos2(response.rect.right() - 15.0, icon_at.y);
            let rect = Rect::from_center_size(at, vec2(22.0, 22.0));
            let clear = ui.interact(rect, ui.scope_id().with("clear"), Sense::click());
            clear.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Show all"));
            let color = if clear.hovered() { p.text } else { p.weak };
            ui.painter()
                .text(at, Align2::CENTER_CENTER, icon::X, font, color);
            if clear.clicked() {
                self.query.clear();
            }
        }
        if response.lost_focus() {
            let (enter, escape) =
                ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
            if escape {
                self.query.clear();
                self.reveal = self.playing;
            } else if enter && !self.query.trim().is_empty() {
                // What was typed last may not be in the rows yet.
                let playlist = controller.playlist();
                let first = playlist
                    .find(&self.query)
                    .first()
                    .map(|&i| playlist.items()[i].id);
                if let Some(id) = first {
                    self.selection.select_only(id);
                    controller.play(id);
                }
            }
        }
    }

    fn menu(&mut self, controller: &mut Controller, ui: &mut Ui) {
        let any = !controller.playlist().items().is_empty();
        if ui.button("Open playlist…").clicked() {
            self.pick(Pick::Playlist, ui);
        }
        if ui
            .add_enabled(any, egui::Button::new("Save playlist as…"))
            .clicked()
        {
            self.pick(Pick::SaveAs, ui);
        }
        if ui
            .add_enabled(any, egui::Button::new("Clear playlist…"))
            .clicked()
        {
            self.open(Dialog::Clear);
        }
        ui.menu_button("Sort by", |ui| {
            for (name, column) in [
                ("Title", Column::Title),
                ("Artist", Column::Artist),
                ("Album", Column::Album),
                ("Track number", Column::Track),
                ("Year", Column::Year),
                ("Length", Column::Length),
                ("Format", Column::Format),
                ("File path", Column::Path),
            ] {
                if ui.button(name).clicked() {
                    self.sort(controller, column);
                }
            }
        });
        ui.separator();
        ui.menu_button("Sound output", |ui| output_menu(controller, ui));
        ui.menu_button("Even out loudness", |ui| {
            let mut mode = controller.replay_gain();
            for (name, value) in [
                ("Off", ReplayGainMode::Off),
                ("Between albums", ReplayGainMode::Album),
                ("Between tracks", ReplayGainMode::Track),
            ] {
                if ui.radio_value(&mut mode, value, name).clicked() {
                    controller.set_replay_gain(value);
                    ui.close();
                }
            }
            ui.separator();
            ui.weak("Uses the ReplayGain tags of the files");
        });
        let mut skip = controller.skip_duplicates();
        let response = ui.checkbox(&mut skip, "Skip duplicates").on_hover_text(
            "Files that are in the playlist already are not added again.\n\
             Only the path is compared: a copy in another folder is added.",
        );
        if response.clicked() {
            controller.set_skip_duplicates(skip);
        }
        let mut enqueue = controller.enqueue();
        let response = ui
            .checkbox(&mut enqueue, "Enqueue by default")
            .on_hover_text("Files opened from the file manager are added, but not played at once");
        if response.clicked() {
            controller.set_enqueue(enqueue);
        }
        let mut tray = controller.tray();
        let mut response = ui.checkbox(&mut tray, "Tray icon").on_hover_text(
            "The music goes on in the system tray when the window is closed.\n\
             Quit with Ctrl + Q, or from the menu here or of the icon.",
        );
        if !self.background.can_hide() {
            response = response.on_hover_text(
                "On Wayland, the window can hide only if this is on when rustbeef starts.",
            );
        }
        if response.clicked() {
            controller.set_tray(tray);
            self.background.show_tray(tray);
        }
        ui.separator();
        if ui.button("Keyboard shortcuts").clicked() {
            self.open(Dialog::Shortcuts);
        }
        if ui.button("Quit").clicked() {
            self.background.quit();
        }
    }

    fn list(&mut self, controller: &mut Controller, ui: &mut Ui) {
        self.refresh_rows(controller);
        let can_move = self.can_move();
        let table = Table {
            playlist: controller.playlist(),
            rows: &self.rows,
            ids: &self.ids,
            selection: &mut self.selection,
            playing: self.playing,
            sorted: self
                .sorted
                .map(|(column, descending, _)| (column, descending)),
            reveal: self.reveal.take(),
            can_move,
            moving: &mut self.moving,
        };
        let area = ui.max_rect();
        let Clicked {
            play,
            play_next,
            sort,
            remove,
            open_folder,
            playing_seen,
            rows_per_page,
            move_to,
        } = table.show(ui);
        self.playing_seen = playing_seen;
        self.rows_per_page = rows_per_page;

        if self.rows.is_empty() {
            let hint = if !controller.playlist().items().is_empty() {
                "Nothing found"
            } else if self.background.is_busy() {
                "Reading files…"
            } else {
                "The playlist is empty. Add files or a folder, or drop them here."
            };
            let color = palette(ui).weak;
            text(
                ui,
                area.shrink(20.0),
                Align2::CENTER_CENTER,
                hint,
                FontId::proportional(15.0),
                color,
            );
        }
        if let Some(id) = play {
            controller.play(id);
        }
        if play_next {
            controller.play_next(self.selection.ids());
        }
        if let Some(column) = sort {
            self.sort(controller, column);
        }
        if remove {
            self.remove(controller);
        }
        if let Some(to) = move_to {
            controller.move_to(self.selection.ids(), to);
        }
        if let Some(folder) = open_folder
            .and_then(|id| controller.playlist().get(id))
            .and_then(|item| item.path.parent())
        {
            let mut command = std::process::Command::new("xdg-open");
            command.arg(folder).stdout(std::process::Stdio::null());
            match command.spawn() {
                // Someone has to wait for it, or it stays as a zombie.
                Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
                Err(e) => self.background.problems().push(format!("xdg-open: {e}")),
            }
        }
    }

    fn player(&mut self, controller: &mut Controller, ui: &mut Ui) {
        let p = palette(ui);
        let area = ui.max_rect();
        ui.painter()
            .hline(area.x_range(), area.top() + 0.5, (1.0, p.line));
        let side = (area.width() * 0.25).clamp(150.0, 330.0);
        let status = controller.status();

        // Left: what is playing. A click shows it in the list.
        let left = Rect::from_x_y_ranges(area.left() + 20.0..=area.left() + side, area.y_range());
        if let Some(item) = controller.playing() {
            let line =
                |y: f32| Rect::from_center_size(pos2(left.center().x, y), vec2(left.width(), 24.0));
            let y = area.center().y;
            let response = ui.interact(
                line(y).expand2(vec2(0.0, 14.0)),
                ui.scope_id().with("playing"),
                Sense::click(),
            );
            response.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, format!("Playing: {}", name(item)))
            });
            text(
                ui,
                line(y - 10.0),
                Align2::LEFT_CENTER,
                &item.title,
                bold(16.0),
                p.text,
            );
            let parts = [item.artist.as_str(), item.album.as_str()];
            let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
            let font = FontId::proportional(14.0);
            text(
                ui,
                line(y + 12.0),
                Align2::LEFT_CENTER,
                &parts.join(" – "),
                font,
                p.weak,
            );
            if response.clicked() {
                self.query.clear();
                self.reveal = Some(item.id);
                self.selection.select_only(item.id);
            }
        }

        // Middle: buttons, and the position below.
        let middle = Rect::from_x_y_ranges(
            area.left() + side + 12.0..=area.right() - side - 12.0,
            area.y_range(),
        );
        let at = |i: f32| pos2(middle.center().x + i * 42.0, area.top() + 38.0);
        let small = icons(18.0);
        let shuffle = controller.playlist().shuffle();
        let color = if shuffle { p.accent } else { p.text };
        let label = if shuffle {
            "Shuffle: on"
        } else {
            "Shuffle: off"
        };
        if icon_button(ui, at(-2.0), icon::SHUFFLE, small.clone(), color, label).clicked() {
            controller.set_shuffle(!shuffle);
        }
        if icon_button(
            ui,
            at(-1.0),
            fill::SKIP_BACK,
            filled(17.0),
            p.text,
            "Previous",
        )
        .clicked()
        {
            controller.previous();
        }
        let playing = status.state == PlayState::Playing;
        let (sign, label) = if playing {
            (fill::PAUSE, "Pause")
        } else {
            (fill::PLAY, "Play")
        };
        ui.painter().circle_filled(at(0.0), 17.0, p.accent);
        if big_button(ui, at(0.0), sign, label).clicked() {
            controller.toggle();
        }
        if icon_button(ui, at(1.0), fill::STOP, filled(17.0), p.text, "Stop").clicked() {
            controller.stop();
        }
        if icon_button(
            ui,
            at(2.0),
            fill::SKIP_FORWARD,
            filled(17.0),
            p.text,
            "Next",
        )
        .clicked()
        {
            controller.next();
        }
        let (sign, color, label, next) = match controller.playlist().repeat() {
            Repeat::Off => (icon::REPEAT, p.text, "Repeat: off", Repeat::All),
            Repeat::All => (icon::REPEAT, p.accent, "Repeat: all", Repeat::One),
            Repeat::One => (
                icon::REPEAT_ONCE,
                p.accent,
                "Repeat: this track",
                Repeat::Off,
            ),
        };
        if icon_button(ui, at(3.0), sign, small.clone(), color, label).clicked() {
            controller.set_repeat(next);
        }
        self.seek_bar(controller, ui, middle);

        // Right: the volume.
        let y = area.center().y;
        let right = Rect::from_x_y_ranges(
            area.right() - side.min(158.0)..=area.right() - 20.0,
            y - 12.0..=y + 12.0,
        );
        let volume = controller.volume();
        let sign = match volume {
            0.0 => icon::SPEAKER_X,
            v if v < 0.5 => icon::SPEAKER_LOW,
            _ => icon::SPEAKER_HIGH,
        };
        let label = if volume > 0.0 { "Mute" } else { "Sound on" };
        if icon_button(ui, pos2(right.left() + 6.0, y), sign, small, p.text, label).clicked() {
            controller.toggle_mute();
        }
        let (response, new) = bar(
            ui,
            right.with_min_x(right.left() + 30.0),
            volume,
            true,
            "Volume",
        );
        if let Some(new) = new {
            controller.set_volume(new);
        }
        if response.hovered() {
            let wheel = ui.input(|i| i.smooth_scroll_delta().y);
            if wheel != 0.0 {
                controller.set_volume(controller.volume() + wheel / 1000.0);
            }
        }
        response.on_hover_text(format!("Volume {:.0} %", controller.volume() * 100.0));
    }

    fn seek_bar(&mut self, controller: &Controller, ui: &Ui, area: Rect) {
        let p = palette(ui);
        let length = controller
            .status()
            .duration
            .filter(|_| self.playing.is_some());
        let position = self.position(controller);
        let y = area.top() + 74.0;
        let bar_area =
            Rect::from_x_y_ranges(area.left() + 58.0..=area.right() - 58.0, y - 3.0..=y + 3.0);
        let value = length.map_or(0.0, |length| {
            position.as_secs_f32() / length.as_secs_f32().max(0.001)
        });
        let (response, new) = bar(ui, bar_area, value, length.is_some(), "Position");
        let to = |share: f32| length.unwrap_or_default().mul_f32(share);
        if new.is_some() {
            self.dragged_to = new;
        }
        let shown = self.dragged_to.map_or(position, to);
        // Jump when the mouse is let go, not at every place on the way.
        if (response.clicked() || response.drag_stopped())
            && let Some(share) = self.dragged_to.take()
        {
            self.jump(controller, to(share));
        }
        if !response.is_pointer_button_down_on() && !response.dragged() {
            self.dragged_to = None;
        }
        if self.playing.is_none() {
            return;
        }
        let font = FontId::proportional(14.0);
        let side = |x: std::ops::RangeInclusive<f32>| Rect::from_x_y_ranges(x, y - 12.0..=y + 12.0);
        let (left, right) = (bar_area.left() - 8.0, bar_area.right() + 8.0);
        text(
            ui,
            side(left - 60.0..=left),
            Align2::RIGHT_CENTER,
            &time(shown),
            font.clone(),
            p.weak,
        );
        let length = length.map(time).unwrap_or_default();
        text(
            ui,
            side(right..=right + 60.0),
            Align2::LEFT_CENTER,
            &length,
            font,
            p.weak,
        );
    }

    fn status_bar(&mut self, controller: &Controller, ui: &mut Ui) {
        let p = palette(ui);
        let area = ui.max_rect();
        ui.painter()
            .hline(area.x_range(), area.top() + 0.5, (1.0, p.line));
        let area = area.shrink2(vec2(14.0, 0.0));
        let font = FontId::proportional(13.0);
        const GAP: f32 = 28.0;

        let playlist = controller.playlist();
        let count = playlist.items().len();
        let mut right = area.right();
        let mut from_right = |ui: &Ui, value: &str| {
            let rect = area.with_max_x(right);
            right -= text(ui, rect, Align2::RIGHT_CENTER, value, font.clone(), p.weak) + GAP;
        };
        from_right(ui, concat!("v", env!("CARGO_PKG_VERSION")));
        from_right(ui, &format!("Total {}", time(playlist.total_duration())));
        from_right(ui, &tracks(count));
        if self.rows.len() != count {
            from_right(ui, &format!("{} found", self.rows.len()));
        }
        if self.background.is_busy() {
            from_right(ui, "Reading files…");
        }
        let problems = self.background.problems().len();
        if problems > 0 {
            let label = if problems == 1 {
                "1 problem".into()
            } else {
                format!("{problems} problems")
            };
            let rect = area.with_max_x(right);
            let mut width = text(
                ui,
                rect,
                Align2::RIGHT_CENTER,
                &label,
                font.clone(),
                p.warning,
            );
            let rect_left = rect.with_max_x(right - width - 5.0);
            let align = Align2::RIGHT_CENTER;
            width += 5.0 + text(ui, rect_left, align, icon::WARNING, icons(14.0), p.warning);
            let rect = rect.with_min_x(right - width).expand2(vec2(6.0, -3.0));
            let response = ui.interact(rect, ui.scope_id().with("problems"), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
            right -= width + GAP;
            if response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                let problems = std::mem::take(&mut *self.background.problems());
                self.open(Dialog::Problems(problems));
            }
        }

        let signal = controller.status().signal;
        let rect = area.with_max_x(right);
        if rect.width() > 100.0
            && let Some(signal) = signal
        {
            let (short, long) = path_of(&signal, controller.volume());
            let align = Align2::RIGHT_CENTER;
            let width = if signal.bit_perfect() {
                let width = text(ui, rect, align, &short, bold(13.0), p.accent) + 5.0;
                let rect = rect.with_max_x(right - width);
                width + text(ui, rect, align, fill::CHECK_CIRCLE, filled(15.0), p.accent)
            } else {
                text(ui, rect, align, &short, font.clone(), p.weak)
            };
            let rect = rect.with_min_x(right - width);
            let response = ui.interact(rect, ui.scope_id().with("signal"), Sense::hover());
            response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &short));
            response.on_hover_text(long);
            right -= width + GAP;
        }

        let mut left = area.left();
        let mut from_left = |ui: &Ui, value: &str, color, gap: f32| {
            let rect = area.with_max_x(right).with_min_x(left);
            if rect.width() > 20.0 {
                left += text(ui, rect, Align2::LEFT_CENTER, value, font.clone(), color) + gap;
            }
        };
        let ids = self.selection.ids();
        let mut selected = playlist
            .items()
            .iter()
            .filter(|item| ids.contains(&item.id));
        match (ids.len(), selected.next()) {
            (1, Some(item)) => {
                from_left(ui, "Selected:", p.weak, 4.0);
                from_left(ui, &item.title, p.text, GAP);
                from_left(
                    ui,
                    &item.duration.map(time).unwrap_or_default(),
                    p.weak,
                    GAP,
                );
                from_left(ui, &format_of(item), p.weak, GAP);
            }
            (n, Some(first)) => {
                let total = selected
                    .chain([first])
                    .filter_map(|item| item.duration)
                    .sum();
                from_left(ui, "Selected:", p.weak, 4.0);
                from_left(ui, &tracks(n), p.text, GAP);
                from_left(ui, &time(total), p.weak, GAP);
            }
            _ => {}
        }
    }

    fn open(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.dialog_is_new = true;
    }

    fn dialogs(&mut self, controller: &mut Controller, ui: &Ui) {
        let Some(dialog) = &self.dialog else { return };
        let is_new = std::mem::take(&mut self.dialog_is_new);
        // The key that has opened the dialog must not answer it as well when it is held down.
        ui.input_mut(|i| {
            i.events.retain(|event| {
                !matches!(
                    event,
                    egui::Event::Key {
                        key: Key::Enter | Key::Space,
                        repeat: true,
                        ..
                    }
                )
            });
        });
        let default_button = |ui: &mut Ui, text: &str| {
            let response = ui.button(text);
            // A click beside the buttons takes the focus away. So does Tab for a moment, on its way.
            let is_lost =
                ui.memory(|m| m.focused().is_none()) && !ui.input(|i| i.key_pressed(Key::Tab));
            if is_new || is_lost {
                response.request_focus();
            }
            response.clicked()
        };
        let mut done = false;
        let mut load = None;
        let response = egui::Modal::new(Id::unique("dialog")).show(ui.ctx(), |ui| {
            ui.set_width(460.0_f32.min(ui.ctx().content_rect().width() - 60.0));
            // The harmless button last, at the right.
            let mut ask = |ui: &mut Ui, yes: &str| {
                ui.add_space(8.0);
                let mut answer = false;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    done |= ui.button("Cancel").clicked();
                    answer = default_button(ui, yes);
                });
                done |= answer;
                answer
            };
            match dialog {
                Dialog::Load(path) => {
                    ui.heading("Replace the playlist?");
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.label(format!(
                        "“{name}” takes the place of the current playlist ({}). No music files are deleted.",
                        tracks(controller.playlist().items().len())
                    ));
                    if ask(ui, "Replace") {
                        load = Some(Job::Load(path.clone()));
                    }
                }
                Dialog::Clear => {
                    ui.heading("Clear the playlist?");
                    ui.label("All tracks are removed from the playlist. No music files are deleted.");
                    if ask(ui, "Clear") {
                        controller.clear();
                    }
                }
                Dialog::Problems(problems) => {
                    ui.heading("Problems");
                    egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                        for problem in problems {
                            ui.label(problem);
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        done |= default_button(ui, "Close");
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(problems.join("\n"));
                        }
                    });
                }
                Dialog::Shortcuts => {
                    ui.heading("Keyboard shortcuts");
                    egui::Grid::new("shortcuts").num_columns(2).spacing([24.0, 5.0]).show(ui, |ui| {
                        for (keys, what) in SHORTCUTS {
                            ui.label(keys);
                            ui.weak(what);
                            ui.end_row();
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        done |= default_button(ui, "Close");
                        ui.weak(concat!("rustbeef ", env!("CARGO_PKG_VERSION")));
                    });
                }
            }
        });
        if let Some(job) = load {
            self.background.send(job);
        }
        if done || response.should_close() {
            self.dialog = None;
        }
    }

    fn position(&self, controller: &Controller) -> Duration {
        match self.jumped {
            Some((to, when)) if when.elapsed() < JUMP_TIME => to,
            _ => controller.status().position,
        }
    }

    fn jump(&mut self, controller: &Controller, to: Duration) {
        if self.playing.is_some() {
            controller.seek(to);
            self.jumped = Some((to, Instant::now()));
        }
    }

    /// The other way round if it is sorted like this already.
    fn sort(&mut self, controller: &mut Controller, column: Column) {
        let descending = matches!(self.sorted, Some((by, false, _)) if by == column);
        controller.sort(column, descending);
        self.sorted = Some((column, descending, controller.playlist().revision()));
    }

    /// Places in a filtered list would say little about places in the whole one.
    fn can_move(&self) -> bool {
        self.query.trim().is_empty()
    }

    fn remove(&mut self, controller: &mut Controller) {
        let next = self.selection.after_removal(&self.ids);
        controller.remove(self.selection.ids());
        if let Some(id) = next {
            self.selection.select_only(id);
            self.reveal = Some(id);
        }
    }

    /// Opens a file dialog. The window goes on meanwhile.
    fn pick(&mut self, pick: Pick, ui: &Ui) {
        if std::mem::replace(&mut self.picking, true) {
            return;
        }
        let (answer, ctx) = (self.picked.0.clone(), ui.ctx().clone());
        std::thread::spawn(move || {
            let _ = answer.send(ask_for(pick));
            ctx.request_repaint();
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        theme::follow_desktop(ctx);
        // Also runs while the window is hidden.
        if ctx.input(|i| i.viewport().close_requested()) && self.background.close_to_tray() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.background.controller().save();
        self.background.finish_saving();
    }
}

fn output_menu(controller: &mut Controller, ui: &mut Ui) {
    let now = controller.device().map(str::to_owned);
    let mut devices = rustbeef_core::devices();
    if let Some(id) = &now
        && !devices.iter().any(|device| device.id == *id)
    {
        devices.push(rustbeef_core::Device {
            id: id.clone(),
            name: format!("{id} (not connected)"),
        });
    }
    let system = ui
        .radio(now.is_none(), "System (shared with other programs)")
        .on_hover_text("The sound server of the desktop mixes all programs");
    if system.clicked() {
        controller.set_device(None);
        ui.close();
    }
    ui.separator();
    ui.weak("Directly to a device (nothing else can use it meanwhile)");
    for device in devices {
        let chosen = now.as_ref() == Some(&device.id);
        let response = ui.radio(chosen, &device.name).on_hover_text(
            "Every file at its own sample rate and unchanged, if the device can do it.\n\
             The volume of the desktop may not apply: rustbeef starts at 30 % with a new one.",
        );
        if response.clicked() {
            controller.set_device(Some(device.id));
            ui.close();
        }
    }
}

fn find_id() -> Id {
    Id::unique("find")
}

fn tracks(n: usize) -> String {
    if n == 1 {
        "1 track".into()
    } else {
        format!("{n} tracks")
    }
}

fn big_button(ui: &Ui, center: egui::Pos2, sign: &str, name: &str) -> egui::Response {
    let p = palette(ui);
    let rect = Rect::from_center_size(center, vec2(36.0, 36.0));
    let response = ui.interact(rect, ui.scope_id().with("play"), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    if response.hovered() || response.has_focus() {
        ui.painter()
            .circle_stroke(center, 19.0, (2.0, p.accent.gamma_multiply(0.5)));
    }
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        sign,
        filled(17.0),
        p.on_accent,
    );
    response.on_hover_text(name)
}

fn ask_for(pick: Pick) -> Option<Job> {
    const LISTS: [&str; 2] = ["m3u8", "m3u"];
    let dialog = rfd::FileDialog::new();
    match pick {
        Pick::Files => {
            // Both cases, because the filter is exact on Linux.
            let types = [&rustbeef_core::AUDIO[..], &["cue", "m3u", "m3u8"]].concat();
            let upper: Vec<String> = types.iter().map(|t| t.to_uppercase()).collect();
            let all: Vec<&str> = types
                .into_iter()
                .chain(upper.iter().map(String::as_str))
                .collect();
            let dialog = dialog
                .set_title("Add files")
                .add_filter("Music and playlists", &all);
            let paths = dialog.add_filter("All files", &["*"]).pick_files()?;
            Some(Job::Add { paths, play: false })
        }
        Pick::Folder => {
            let paths = dialog.set_title("Add folder").pick_folders()?;
            Some(Job::Add { paths, play: false })
        }
        Pick::Playlist => {
            let dialog = dialog
                .set_title("Open playlist")
                .add_filter("Playlists", &LISTS);
            dialog.pick_file().map(Job::Load)
        }
        Pick::SaveAs => {
            let dialog = dialog
                .set_title("Save playlist")
                .add_filter("Playlists", &LISTS);
            let mut path = dialog.set_file_name("playlist.m3u8").save_file()?;
            let is_list = path
                .extension()
                .is_some_and(|e| LISTS.iter().any(|l| e.eq_ignore_ascii_case(l)));
            if !is_list {
                path.as_mut_os_string().push(".m3u8");
                // The dialog has only asked about the name without it.
                if path.exists() {
                    let text = format!("{} exists already. Replace it?", path.display());
                    let ask = rfd::MessageDialog::new()
                        .set_title("Save playlist")
                        .set_description(text);
                    if ask.set_buttons(rfd::MessageButtons::YesNo).show()
                        != rfd::MessageDialogResult::Yes
                    {
                        return None;
                    }
                }
            }
            Some(Job::Save(path))
        }
    }
}

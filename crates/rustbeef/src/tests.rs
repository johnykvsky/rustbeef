//! Uses the window like a person would, but without opening it.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, PointerButton, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rustbeef_core::{Controller, Item, PlayState, Player, Repeat};

use crate::app::App;
use crate::background::{Background, Job};
use crate::tray::Tray;

/// A bus of its own, so that the desktop does not notice the test.
pub struct Bus(Child, String);

impl Bus {
    pub fn start() -> Self {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is needed for this test");
        let mut address = String::new();
        let out = child.stdout.take().unwrap();
        BufReader::new(out).read_line(&mut address).unwrap();
        Self(child, address.trim().into())
    }

    pub fn connect(&self) -> zbus::connection::Builder<'static> {
        zbus::connection::Builder::address(self.1.as_str())
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rustbeef-core/tests/fixtures")
}

fn item(title: &str, artist: &str, album: &str, seconds: u64) -> Item {
    let path = fixtures().join("full.flac");
    let info = rustbeef_core::AudioInfo {
        codec: "FLAC".into(),
        sample_rate: 44_100,
        channels: 2,
        bits: Some(16),
        frames: None,
        kbps: Some(894),
    };
    Item {
        path,
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        duration: Some(Duration::from_secs(seconds)),
        info,
        ..Default::default()
    }
}

fn songs() -> Vec<Item> {
    let (harbour, night) = ("Harbour Lights", "Night Shift");
    vec![
        item("Low Tide", "Mara Venn", harbour, 252),
        item("Harbour Lights", "Mara Venn", harbour, 318),
        item("Salt and Iron", "Mara Venn", harbour, 227),
        item("Clocking In", "The Quiet Engines", night, 198),
        item("Fluorescent", "The Quiet Engines", night, 243),
        item("Gęśla jaźń", "Zespół", "Łąka", 471),
    ]
}

struct Window {
    harness: Harness<'static, App>,
    background: std::sync::Arc<Background>,
}

impl Window {
    fn new(items: Vec<Item>) -> Self {
        Self::with(Harness::builder().with_size([1100.0, 700.0]), items)
    }

    fn with(builder: egui_kittest::HarnessBuilder<App>, items: Vec<Item>) -> Self {
        Self::build(builder, items, true)
    }

    fn build(builder: egui_kittest::HarnessBuilder<App>, items: Vec<Item>, can_hide: bool) -> Self {
        let ctx = egui::Context::default();
        let mut controller = Controller::new(Player::silent(), None);
        controller.add(items, None);
        let background = Background::start(controller, ctx.clone(), can_hide);
        let app = App::new(background.clone(), &ctx);
        let mut ready = false;
        let harness = builder.with_step_dt(1.0 / 60.0).build_ui_state(
            move |ui, app: &mut App| {
                // The harness has a context of its own.
                if !std::mem::replace(&mut ready, true) {
                    crate::theme::install(ui.ctx());
                    ui.ctx().request_repaint();
                    return;
                }
                app.show(ui);
            },
            app,
        );
        let mut this = Self {
            harness,
            background,
        };
        this.run();
        this
    }

    fn run(&mut self) {
        self.harness.run_steps(4);
    }

    fn controller(&self) -> std::sync::MutexGuard<'_, Controller> {
        self.background.controller()
    }

    fn titles(&self) -> Vec<String> {
        self.controller()
            .playlist()
            .items()
            .iter()
            .map(|item| item.title.clone())
            .collect()
    }

    fn playing(&self) -> Option<String> {
        self.controller().playing().map(|item| item.title.clone())
    }

    fn state(&self) -> PlayState {
        self.controller().status().state
    }

    fn click(&mut self, label: &str) {
        self.harness.get_by_label(label).click();
        self.run();
    }

    /// Rows are named after everything that they show.
    fn row(&self, title: &str) -> egui_kittest::Node<'_> {
        let row = format!("{title}, ");
        self.harness
            .get_by(move |node| node.label().is_some_and(|label| label.starts_with(&row)))
    }

    fn has_row(&self, title: &str) -> bool {
        let row = format!("{title}, ");
        self.harness
            .query_all_by(move |node| node.label().is_some_and(|label| label.starts_with(&row)))
            .next()
            .is_some()
    }

    fn click_row(&mut self, title: &str, modifiers: Modifiers) {
        self.row(title).click_modifiers(modifiers);
        self.run();
        // The next click must not count as the second one of a double click.
        self.wait(400);
    }

    /// On the clock of the window.
    fn wait(&mut self, milliseconds: u64) {
        for _ in 0..(milliseconds / 16 + 1) {
            self.harness.step();
        }
    }

    fn double_click_row(&mut self, title: &str) {
        self.row(title).click();
        self.harness.step();
        self.row(title).click();
        self.run();
    }

    fn key(&mut self, modifiers: Modifiers, key: Key) {
        self.harness.key_press_modifiers(modifiers, key);
        self.run();
    }

    fn type_text(&mut self, text: &str) {
        self.harness.event(Event::Text(text.into()));
        self.run();
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "never: {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.run();
        }
        self.run();
    }
}

#[derive(Debug)]
struct Dropped(std::path::PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        unreachable!("only the path is used")
    }
}

const NONE: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::COMMAND;

#[test]
fn double_click_plays_and_space_pauses() {
    let mut w = Window::new(songs());
    w.double_click_row("Salt and Iron");
    w.until("playing", |w| w.state() == PlayState::Playing);
    assert_eq!(w.playing().as_deref(), Some("Salt and Iron"));
    w.harness.get_by_label("Playing: Mara Venn - Salt and Iron");
    w.key(NONE, Key::Space);
    w.until("paused", |w| w.state() == PlayState::Paused);
    w.click("Play");
    w.until("playing again", |w| w.state() == PlayState::Playing);
    w.click("Next");
    w.until("next", |w| w.playing().as_deref() == Some("Clocking In"));
    w.key(CTRL, Key::ArrowLeft);
    w.until("previous", |w| {
        w.playing().as_deref() == Some("Salt and Iron")
    });
    w.click("Stop");
    w.until("stopped", |w| w.state() == PlayState::Stopped);
}

#[test]
fn a_track_is_followed_by_the_next_without_the_window() {
    let mut items = songs();
    for item in &mut items {
        // 0.2 seconds
        item.end = Some(15);
    }
    let mut w = Window::new(items);
    w.double_click_row("Low Tide");
    // Not drawn meanwhile, as if it were minimized.
    let start = Instant::now();
    while w.state() == PlayState::Stopped && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
    while w.state() != PlayState::Stopped && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(w.state(), PlayState::Stopped);
    let controller = w.controller();
    let list = controller.playlist();
    assert_eq!(list.current(), list.items().last().map(|item| item.id));
}

#[test]
fn select_and_remove() {
    let mut w = Window::new(songs());
    w.click_row("Harbour Lights", NONE);
    w.click_row("Clocking In", Modifiers::SHIFT);
    w.click_row("Salt and Iron", CTRL);
    w.key(NONE, Key::Delete);
    assert_eq!(
        w.titles(),
        ["Low Tide", "Salt and Iron", "Fluorescent", "Gęśla jaźń"]
    );
    // The next one is selected now.
    w.key(NONE, Key::Delete);
    assert_eq!(w.titles(), ["Low Tide", "Fluorescent", "Gęśla jaźń"]);
    w.key(CTRL, Key::A);
    w.key(NONE, Key::Delete);
    assert!(w.titles().is_empty());
    assert!(fixtures().join("full.flac").exists());
}

#[test]
fn keys_select_and_play() {
    let mut w = Window::new(songs());
    for _ in 0..3 {
        w.key(NONE, Key::ArrowDown);
    }
    w.key(NONE, Key::Enter);
    assert_eq!(w.playing().as_deref(), Some("Salt and Iron"));
    w.key(NONE, Key::Home);
    w.key(Modifiers::SHIFT, Key::ArrowDown);
    w.key(NONE, Key::Delete);
    assert_eq!(w.titles().len(), 4);
    assert_eq!(w.titles()[0], "Salt and Iron");
}

impl Window {
    /// Presses on a row, moves the mouse there, and lets go if wanted.
    fn drag(&mut self, title: &str, to: egui::Pos2, drop: bool) {
        let from = self.row(title).rect().center();
        self.harness.drag_at(from);
        self.harness.step();
        for step in 1..=5 {
            self.harness
                .hover_at(from + (to - from) * (step as f32 / 5.0));
            self.harness.step();
        }
        if drop {
            self.let_go(to);
        }
    }

    fn let_go(&mut self, pos: egui::Pos2) {
        self.harness.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: NONE,
        });
        self.run();
        self.wait(400);
    }
}

#[test]
fn drag_tracks_to_another_place() {
    let mut w = Window::new(songs());
    let to = w.row("Clocking In").rect().center_bottom();
    w.drag("Low Tide", to, true);
    let order = [
        "Harbour Lights",
        "Salt and Iron",
        "Clocking In",
        "Low Tide",
        "Fluorescent",
        "Gęśla jaźń",
    ];
    assert_eq!(w.titles(), order);

    // Several at once, to the top.
    w.click_row("Salt and Iron", NONE);
    w.click_row("Fluorescent", CTRL);
    let to = w.row("Harbour Lights").rect().center_top();
    w.drag("Fluorescent", to, true);
    let order = [
        "Salt and Iron",
        "Fluorescent",
        "Harbour Lights",
        "Clocking In",
        "Low Tide",
        "Gęśla jaźń",
    ];
    assert_eq!(w.titles(), order);

    // Not at all: to where it is, out of the list, or given up with Escape.
    let to = w.row("Low Tide").rect().center() + egui::vec2(100.0, 3.0);
    w.drag("Low Tide", to, true);
    w.drag("Low Tide", pos2(500.0, 660.0), true);
    let to = w.row("Salt and Iron").rect().center_top();
    w.drag("Low Tide", to, false);
    w.key(NONE, Key::Escape);
    w.let_go(to);
    assert_eq!(w.titles(), order);
    assert_eq!(w.playing(), None);

    // Found rows stay where they are.
    w.key(CTRL, Key::F);
    w.type_text("lights");
    let to = w.row("Salt and Iron").rect().center_top();
    w.drag("Harbour Lights", to, true);
    assert_eq!(w.titles(), order);
}

#[test]
fn drag_scrolls_a_long_list() {
    let items = (0..200)
        .map(|i| item(&format!("Song {i}"), "Artist", "Album", 200))
        .collect();
    let mut w = Window::new(items);
    let last = w.row("Song 10").rect();
    let to = pos2(last.center().x, 560.0);
    w.drag("Song 1", to, false);
    w.wait(8000);
    assert!(w.has_row("Song 199"));
    w.let_go(to);
    assert!(
        w.titles()
            .iter()
            .position(|title| title == "Song 1")
            .unwrap()
            > 180
    );
}

#[test]
fn keys_move_tracks() {
    let mut w = Window::new(songs());
    w.click_row("Harbour Lights", NONE);
    w.key(Modifiers::ALT, Key::ArrowDown);
    w.key(Modifiers::ALT, Key::ArrowDown);
    assert_eq!(w.titles()[3], "Harbour Lights");
    for _ in 0..5 {
        w.key(Modifiers::ALT, Key::ArrowUp);
    }
    assert_eq!(w.titles()[0], "Harbour Lights");
    w.key(NONE, Key::End);
    w.key(Modifiers::ALT, Key::ArrowDown);
    assert_eq!(w.titles()[5], "Gęśla jaźń");
}

#[test]
fn the_menu_of_a_row() {
    let mut w = Window::new(songs());
    w.row("Fluorescent").click_secondary();
    w.run();
    w.click("Remove from playlist");
    assert!(!w.titles().contains(&"Fluorescent".into()));
    assert_eq!(w.titles().len(), 5);
}

#[test]
fn find() {
    let mut w = Window::new(songs());
    w.key(CTRL, Key::A);
    w.key(CTRL, Key::F);
    w.type_text("quiet");
    // Goes into the field, and does not start the music.
    w.key(NONE, Key::Space);
    w.type_text(" ");
    w.type_text("fluo");
    assert!(w.has_row("Fluorescent") && !w.has_row("Low Tide"));
    assert_eq!(w.playing(), None);
    w.key(NONE, Key::Enter);
    assert_eq!(w.playing().as_deref(), Some("Fluorescent"));
    // Only what is seen can be removed.
    w.key(NONE, Key::Delete);
    assert_eq!(w.titles().len(), 5);
    w.key(NONE, Key::Escape);
    assert!(w.has_row("Low Tide"));

    w.key(CTRL, Key::F);
    w.type_text("GĘŚLA");
    assert!(w.has_row("Gęśla jaźń") && !w.has_row("Low Tide"));
    w.key(NONE, Key::Escape);
    assert!(w.has_row("Low Tide"));
}

#[test]
fn sort_by_a_heading() {
    let mut w = Window::new(songs());
    w.click("Sort by Length");
    assert_eq!(w.titles()[0], "Clocking In");
    w.wait(400);
    w.click("Sort by Length");
    assert_eq!(w.titles()[0], "Gęśla jaźń");
    w.click("Sort by Title");
    assert_eq!(w.titles()[0], "Clocking In");
}

#[test]
fn shuffle_repeat_and_volume() {
    let mut w = Window::new(songs());
    w.click("Shuffle: off");
    assert!(w.controller().playlist().shuffle());
    w.click("Repeat: off");
    w.click("Repeat: all");
    assert_eq!(w.controller().playlist().repeat(), Repeat::One);
    w.click("Repeat: this track");
    w.click("Volume");
    assert!((w.controller().volume() - 0.5).abs() < 0.02);
    w.click("Mute");
    assert_eq!(w.controller().volume(), 0.0);
    w.click("Sound on");
    assert!((w.controller().volume() - 0.5).abs() < 0.02);
}

#[test]
fn escape_hides_the_window_only_if_there_is_a_tray() {
    let mut w = Window::new(songs());
    w.double_click_row("Low Tide");
    w.key(NONE, Key::Escape);
    assert!(!w.background.is_hidden());
    assert!(!w.background.close_to_tray());

    w.background.use_tray(Tray::fake());
    // The search first.
    w.key(Modifiers::COMMAND, Key::F);
    w.harness
        .input_mut()
        .events
        .push(Event::Text("tide".into()));
    w.run();
    w.key(NONE, Key::Escape);
    assert!(!w.background.is_hidden());
    assert!(w.has_row("Salt and Iron"));
    w.key(NONE, Key::Escape);
    assert!(w.background.is_hidden());
    w.until("playing", |w| w.state() == PlayState::Playing);
    w.background.show_window();
    assert!(!w.background.is_hidden());

    assert!(w.background.close_to_tray());
    w.background.quit();
    assert!(!w.background.close_to_tray());
}

#[test]
fn closing_quits_where_windows_cannot_hide() {
    let w = Window::build(Harness::builder(), songs(), false);
    w.background.use_tray(Tray::fake());
    assert!(!w.background.close_to_tray());
    assert!(!w.background.is_hidden());
}

#[test]
fn a_hidden_window_comes_back_when_the_tray_is_gone() {
    let w = Window::new(songs());
    let (tray, panel) = (Tray::fake(), Tray::fake());
    panel.lose(&Arc::downgrade(&w.background));
    assert!(!panel.is_online());
    w.background.use_tray(tray);
    assert!(w.background.close_to_tray());
    panel.lose(&Arc::downgrade(&w.background));
    assert!(!w.background.is_hidden());
}

#[test]
fn play_next_from_the_menu() {
    let mut w = Window::new(songs());
    w.double_click_row("Low Tide");
    let at = w.row("Fluorescent").rect().center();
    for pressed in [true, false] {
        w.harness.input_mut().events.push(Event::PointerMoved(at));
        w.harness.input_mut().events.push(Event::PointerButton {
            pos: at,
            button: PointerButton::Secondary,
            pressed,
            modifiers: NONE,
        });
        w.run();
    }
    w.click("Play next");
    assert_eq!(
        w.titles()[..3],
        ["Low Tide", "Fluorescent", "Harbour Lights"]
    );
}

#[test]
fn drag_the_position() {
    let mut w = Window::new(songs());
    w.double_click_row("Low Tide");
    w.until("playing", |w| w.state() == PlayState::Playing);
    w.key(NONE, Key::Space);
    w.until("paused", |w| w.state() == PlayState::Paused);
    let bar = w.harness.get_by_label("Position").rect();
    let at = |share: f32| {
        pos2(
            bar.left() + 6.0 + (bar.width() - 12.0) * share,
            bar.center().y,
        )
    };
    w.harness.drag_at(at(0.1));
    w.harness.step();
    w.harness.hover_at(at(0.8));
    w.harness.step();
    let before = w.controller().status().position;
    w.harness.step();
    assert_eq!(w.controller().status().position, before);
    w.harness.event(Event::PointerButton {
        pos: at(0.8),
        button: PointerButton::Primary,
        pressed: false,
        modifiers: NONE,
    });
    w.run();
    let end = w.controller().status().duration.unwrap();
    w.until("jumped", |w| {
        w.controller().status().position.abs_diff(end.mul_f32(0.8)) < Duration::from_millis(30)
    });
}

#[test]
fn clear_asks_first() {
    let mut w = Window::new(songs());
    for (answer, left) in [("Cancel", 6), ("Clear", 0)] {
        w.click("Menu");
        w.click("Clear playlist…");
        // Keys are for the dialog now.
        w.key(NONE, Key::Delete);
        w.click(answer);
        assert_eq!(w.titles().len(), left);
    }
    w.harness.get_by_label("Menu");
}

#[test]
fn enter_presses_the_default_button() {
    let mut w = Window::new(songs());
    // Also when something else had the focus.
    w.key(CTRL, Key::F);
    w.click("Menu");
    w.click("Keyboard shortcuts");
    assert!(w.harness.get_by_label("Close").is_focused());
    w.key(NONE, Key::Enter);
    assert!(w.harness.query_by_label("Close").is_none());

    // Tab goes to the other button.
    w.click("Menu");
    w.click("Clear playlist…");
    w.key(NONE, Key::Tab);
    assert!(w.harness.get_by_label("Cancel").is_focused());
    w.key(NONE, Key::Enter);
    assert!(w.harness.query_by_label("Cancel").is_none());
    assert_eq!(w.titles().len(), 6);

    w.click("Menu");
    w.click("Clear playlist…");
    w.key(NONE, Key::Escape);
    assert!(w.harness.query_by_label("Cancel").is_none());
    assert_eq!(w.titles().len(), 6);

    w.click("Menu");
    w.click("Clear playlist…");
    w.key(NONE, Key::Enter);
    assert!(w.titles().is_empty());
}

#[test]
fn a_click_in_a_dialog_leaves_enter_to_the_default_button() {
    let mut w = Window::new(songs());
    w.click("Menu");
    w.click("Clear playlist…");
    let text = "All tracks are removed from the playlist. No music files are deleted.";
    let pos = w.harness.get_by_label(text).rect().center();
    for pressed in [true, false] {
        w.harness.hover_at(pos);
        w.harness.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: NONE,
        });
        w.harness.step();
    }
    w.run();
    assert!(w.harness.get_by_label("Clear").is_focused());
    // Tab still goes round, in both directions.
    for modifiers in [NONE, Modifiers::SHIFT] {
        for button in ["Cancel", "Clear", "Cancel", "Clear"] {
            w.key(modifiers, Key::Tab);
            assert!(w.harness.get_by_label(button).is_focused());
        }
    }
    w.key(NONE, Key::Enter);
    assert!(w.titles().is_empty());
}

#[test]
fn a_held_enter_does_not_answer_a_dialog() {
    let mut w = Window::new(songs());
    let press = Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: NONE,
    };
    w.click("Menu");
    w.harness.get_by_label("Clear playlist…").focus();
    w.run();
    for _ in 0..5 {
        w.harness.event(press.clone());
        w.run();
    }
    w.harness.get_by_label("Cancel");
    assert_eq!(w.titles().len(), 6);
}

#[test]
fn files_are_dropped_and_problems_told() {
    let mut w = Window::new(vec![]);
    let dropped = |path| -> egui::DroppedFileHandle { std::sync::Arc::new(Dropped(path)) };
    w.harness.input_mut().dropped_files = vec![
        dropped(fixtures().join("tagged.flac")),
        dropped("/does/not/exist.mp3".into()),
    ];
    w.until("read", |w| {
        !w.titles().is_empty() && !w.background.is_busy()
    });
    assert!(w.has_row("Zażółć gęślą"));
    w.run();
    w.click("1 problem");
    w.harness.get_by_label_contains("/does/not/exist.mp3");
    w.click("Copy");
    w.key(NONE, Key::Enter);
    assert!(w.background.problems().is_empty());
}

#[test]
fn a_file_opened_again_is_added_once_unless_wanted() {
    let mut w = Window::new(vec![]);
    let open = |w: &mut Window| {
        w.background.send(Job::Add {
            paths: vec![fixtures().join("tagged.flac")],
            play: true,
        });
        w.until("read", |w| !w.background.is_busy());
    };
    for _ in 0..3 {
        open(&mut w);
    }
    assert_eq!(w.titles().len(), 1);
    assert!(w.controller().playing().is_some());
    w.click("Menu");
    w.click("Skip duplicates");
    assert!(!w.controller().skip_duplicates());
    open(&mut w);
    assert_eq!(w.titles().len(), 2);
}

#[test]
fn opened_files_are_played_or_only_added() {
    let mut w = Window::new(vec![]);
    w.click("Menu");
    w.click("Enqueue by default");
    w.background.open(vec![fixtures().join("tagged.flac")]);
    w.until("read", |w| !w.background.is_busy());
    assert_eq!(w.titles().len(), 1);
    assert!(w.controller().playing().is_none());
    w.controller().set_enqueue(false);
    w.background.open(vec![fixtures().join("tagged.flac")]);
    w.until("read", |w| !w.background.is_busy());
    assert_eq!(w.titles().len(), 1);
    assert!(w.controller().playing().is_some());
}

#[test]
fn a_broken_list_does_not_replace_the_playlist() {
    let mut w = Window::new(songs());
    w.background.send(Job::Load("/does/not/exist.m3u".into()));
    w.until("told", |w| {
        !w.background.problems().is_empty() && !w.background.is_busy()
    });
    assert_eq!(w.titles().len(), 6);
}

#[test]
fn a_very_long_playlist() {
    let items = (0..50_000)
        .map(|i| item(&format!("Song {i}"), "Artist", "Album", 200))
        .collect();
    let mut w = Window::new(items);
    let start = Instant::now();
    w.harness.run_steps(50);
    let frame = start.elapsed() / 50;
    println!("one frame: {frame:?}");
    w.key(NONE, Key::End);
    assert!(w.has_row("Song 49999"));
    assert!(!w.has_row("Song 0"));
}

/// `make screenshots`: pictures of the window, to look at.
#[cfg(feature = "screenshots")]
#[test]
fn screenshots() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots");
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
        for (size, suffix) in [([1100.0, 700.0], ""), ([620.0, 380.0], "-small")] {
            let builder = Harness::builder().with_size(size).with_theme(theme).wgpu();
            let mut w = Window::with(builder, songs());
            w.double_click_row("Harbour Lights");
            w.until("playing", |w| w.state() == PlayState::Playing);
            std::thread::sleep(Duration::from_millis(900));
            w.key(NONE, Key::Space);
            w.until("paused", |w| w.state() == PlayState::Paused);
            w.wait(400);
            w.click("Sort by Length");
            w.click_row("Fluorescent", NONE);
            w.background.send(Job::Add {
                paths: vec!["/not/there.mp3".into()],
                play: false,
            });
            w.until("told", |w| !w.background.problems().is_empty());
            w.harness.hover_at(pos2(300.0, 160.0));
            let mut save = |what: &str| {
                w.run();
                let picture = w.harness.render().unwrap();
                picture
                    .save(dir.join(format!("{name}{suffix}{what}.png")))
                    .unwrap();
                w.click("Menu");
            };
            save("");
            save("-menu");
            w.key(NONE, Key::Escape);
            w.wait(400);
            let to = w.row("Low Tide").rect().center_top();
            w.drag("Fluorescent", to, false);
            let picture = w.harness.render().unwrap();
            picture
                .save(dir.join(format!("{name}{suffix}-drag.png")))
                .unwrap();
        }
    }
}

#[test]
fn a_device_is_used_directly_and_the_status_bar_says_what_happens() {
    let mut window = Window::new(songs());
    let id = window.controller().playlist().items()[0].id;
    window.controller().play(id);
    window.until("playing", |window| {
        window.controller().status().signal.is_some()
    });
    window.run();
    window
        .harness
        .get_by_label("44.1 kHz / 16 bit » system, converted to 48 kHz");

    // Quiet at first: nobody knows how loud the device is.
    window
        .controller()
        .set_device(Some("hw:CARD=Gone,DEV=0".into()));
    assert_eq!(window.controller().volume(), 0.3);
    let direct = |window: &Window| {
        let signal = window.controller().status().signal;
        signal.is_some_and(|signal| signal.exclusive)
    };
    window.until("direct", |window| direct(window));
    window.run();
    window
        .harness
        .get_by_label("44.1 kHz / 16 bit » device, volume 30 %");
    window.controller().set_volume(1.0);
    window.until("full volume", |window| {
        let signal = window.controller().status().signal;
        signal.is_some_and(|signal| signal.bit_perfect())
    });
    window.run();
    window
        .harness
        .get_by_label("Bit-perfect: 44.1 kHz / 16 bit » device");

    window.click("Menu");
    window.click("Sound output");
    window
        .harness
        .get_by_label("hw:CARD=Gone,DEV=0 (not connected)");
    window.click("System (shared with other programs)");
    assert_eq!(window.controller().device(), None);
    window.until("shared again", |window| !direct(window));
}

#[test]
fn escape_leaves_an_empty_search_before_it_hides_the_window() {
    let mut w = Window::new(songs());
    w.background.use_tray(Tray::fake());
    w.key(Modifiers::COMMAND, Key::F);
    w.key(NONE, Key::Escape);
    assert!(!w.background.is_hidden());
    w.key(NONE, Key::Escape);
    assert!(w.background.is_hidden());
}

#[test]
fn a_held_space_pauses_once() {
    let mut w = Window::new(songs());
    w.double_click_row("Low Tide");
    w.until("playing", |w| w.state() == PlayState::Playing);
    // egui itself finds out that the later ones are repeats.
    let press = |w: &mut Window| {
        w.harness.event(Event::Key {
            key: Key::Space,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: NONE,
        });
        w.harness.step();
    };
    press(&mut w);
    w.until("paused", |w| w.state() == PlayState::Paused);
    for _ in 0..5 {
        press(&mut w);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(w.state(), PlayState::Paused);
    }
}

#[test]
fn a_playlist_is_saved_even_if_the_program_ends_while_files_are_read() {
    let dir = std::env::temp_dir().join(format!("rustbeef-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut controller = Controller::new(Player::silent(), None);
    controller.add(songs(), None);
    let background = Background::start(controller, egui::Context::default(), true);
    background.send(Job::Add {
        paths: vec![fixtures().join("full.flac"); 2000],
        play: false,
    });
    let list = dir.join("list.m3u8");
    background.send(Job::Save(list.clone()));
    background.send(Job::Save(dir.join("no/such/folder.m3u8")));
    background.finish_saving();
    assert!(background.is_busy());
    let text = std::fs::read_to_string(list);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(text.unwrap().contains("Low Tide"));
    assert_eq!(background.problems().len(), 1);
}

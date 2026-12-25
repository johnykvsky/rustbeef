//! rustbeef, a simple music player for local files.

mod app;
mod background;
mod icon;
mod instance;
mod list;
mod mpris;
mod selection;
mod system_theme;
#[cfg(test)]
mod tests;
mod theme;
mod tray;
mod tray_icon;
mod widgets;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rustbeef_core::{Controller, Player, Store};

use background::Background;
use instance::Instance;

const USAGE: &str = "\
Usage: rustbeef [FILE | FOLDER]...

Adds music, cue sheets and M3U lists to the playlist and plays them
(or only adds them, with Menu > Enqueue by default).
Without any, goes on with the last playlist.

  -h, --help       show this
  -V, --version    show the version
";

fn main() -> ExitCode {
    let mut paths = Vec::new();
    let mut only_paths = false;
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            _ if only_paths => paths.push(PathBuf::from(arg)),
            Some("--") => only_paths = true,
            Some("-h" | "--help") => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") => {
                println!("rustbeef {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some(option) if option.starts_with('-') => {
                eprint!("rustbeef: unknown option {option}\n\n{USAGE}");
                return ExitCode::from(2);
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    match run(paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rustbeef: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(paths: Vec<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::in_home();
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let dir = runtime.filter(|dir| dir.is_absolute());
    let dir = dir.or_else(|| store.as_ref().map(|store| store.dir().to_owned()));
    let dir = dir.ok_or("neither HOME nor XDG_RUNTIME_DIR is set")?;
    let listener = match instance::claim(&dir, &paths)? {
        Instance::First(listener) => listener,
        Instance::Told => return Ok(()),
    };

    system_theme::start();
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("rustbeef")
            .with_app_id("rustbeef")
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([620.0, 320.0])
            .with_drag_and_drop(true)
            .with_icon(egui::IconData {
                rgba: icon::rgba(64),
                width: 64,
                height: 64,
            }),
        persistence_path: store.as_ref().map(|store| store.dir().join("window.ron")),
        // Added by the theme when it is needed.
        system_font_fallback: false,
        ..Default::default()
    };
    // Controller reads it later, but the kind of window is chosen now.
    let wants_tray = store.as_ref().is_none_or(|store| store.wants_tray());
    let can_hide = tray::can_hide(&mut options, wants_tray);
    eframe::run_native(
        "rustbeef",
        options,
        Box::new(move |cc| {
            system_theme::set_egui_context(&cc.egui_ctx);
            let controller = Controller::new(Player::new(), store);
            let background = Background::start(controller, cc.egui_ctx.clone(), can_hide);
            if !paths.is_empty() {
                background.open(paths);
            }
            mpris::start(&background);
            let tray = background.controller().tray();
            background.show_tray(tray);
            let weak = Arc::downgrade(&background);
            listener.listen(move |paths| {
                let Some(background) = weak.upgrade() else {
                    return false;
                };
                if !paths.is_empty() {
                    background.open(paths);
                }
                background.show_window();
                true
            });
            Ok(Box::new(app::App::new(background, &cc.egui_ctx)))
        }),
    )
    .map_err(|e| format!("could not open the window: {e}").into())
}

//! The icon in the system tray, which KDE, Cinnamon, XFCE and others show, and GNOME with an
//! extension.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use rustbeef_core::Controller;

use crate::background::Background;
use crate::icon;
use crate::tray_icon::{Entry, Event, Look, Picture, TrayIcon};

/// The icon, which is removed on drop.
pub struct Tray {
    /// Without a tray there is no way back to a hidden window. False until the desktop has
    /// answered.
    online: Arc<AtomicBool>,
    _icon: Option<TrayIcon>,
}

impl Tray {
    /// Returns at once. The desktop is asked on a thread, as it can be slow.
    pub fn start(background: Weak<Background>) -> Self {
        let online = Arc::new(AtomicBool::new(false));
        let shown = online.clone();
        let (icon, run) = TrayIcon::new(look(), move |event| tell(event, &shown, &background));
        std::thread::spawn(move || {
            if let Err(e) = zbus::block_on(run) {
                eprintln!("rustbeef: no system tray: {e}");
            }
        });
        Self {
            online,
            _icon: Some(icon),
        }
    }

    #[cfg(test)]
    pub fn fake() -> Self {
        Self {
            online: Arc::new(AtomicBool::new(true)),
            _icon: None,
        }
    }

    /// As if the panel had ended.
    #[cfg(test)]
    pub fn lose(&self, background: &Weak<Background>) {
        tell(Event::Online(false), &self.online, background);
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Relaxed)
    }
}

/// Whether the window can hide in the tray. Wayland has no way for that, so with the tray turned
/// on, this chooses X11 (`XWayland`) there.
pub fn can_hide(options: &mut eframe::NativeOptions, wants_tray: bool) -> bool {
    use winit::platform::x11::EventLoopBuilderExtX11;
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !set("WAYLAND_DISPLAY") && !set("WAYLAND_SOCKET") {
        return true;
    }
    if !wants_tray || !set("DISPLAY") {
        return false;
    }
    options.event_loop_builder = Some(Box::new(|builder| {
        builder.with_x11();
    }));
    true
}

fn look() -> Look {
    const SIZE: usize = 64;
    Look {
        id: "rustbeef",
        title: "rustbeef".into(),
        detail: String::new(),
        pictures: vec![Picture::from_rgba(SIZE, icon::rgba(SIZE))],
        menu: vec![
            Entry::item("show", "Show rustbeef"),
            Entry::separator(),
            Entry::item("toggle", "Play / pause"),
            Entry::item("previous", "Previous"),
            Entry::item("next", "Next"),
            Entry::separator(),
            Entry::item("quit", "Quit"),
        ],
    }
}

fn tell(event: Event, online: &AtomicBool, background: &Weak<Background>) {
    if let Event::Online(shown) = event {
        online.store(shown, Relaxed);
    }
    let Some(background) = background.upgrade() else {
        return;
    };
    let control = |act: fn(&mut Controller)| {
        act(&mut background.controller());
        background.redraw();
    };
    match event {
        Event::Online(true) => {}
        Event::Online(false) => background.tray_gone(),
        Event::Click => background.toggle_window(),
        Event::MiddleClick | Event::Menu("toggle") => control(Controller::toggle),
        Event::Menu("previous") => control(Controller::previous),
        Event::Menu("next") => control(Controller::next),
        Event::Menu("show") => background.show_window(),
        Event::Menu("quit") => background.quit(),
        Event::Menu(_) => {}
    }
}

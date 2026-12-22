//! The icon in the system tray: a StatusNotifierItem on D-Bus, which KDE, Cinnamon, XFCE and others
//! show, and GNOME with an extension.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use rustbeef_core::Controller;

use crate::background::Background;
use crate::icon;

pub struct Tray {
    /// Without a tray there is no way back to a hidden window.
    online: Arc<AtomicBool>,
    handle: Option<Handle<Icon>>,
}

impl Tray {
    /// Fails if the desktop has no tray. Waits for the desktop, so not for the thread that draws.
    pub fn start(background: Weak<Background>) -> Result<Self, ksni::Error> {
        let online = Arc::new(AtomicBool::new(true));
        let icon = Icon {
            background,
            online: online.clone(),
        };
        Ok(Self {
            online,
            handle: Some(icon.spawn()?),
        })
    }

    #[cfg(test)]
    pub fn fake() -> Self {
        Self {
            online: Arc::new(AtomicBool::new(true)),
            handle: None,
        }
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Relaxed)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            handle.shutdown();
        }
    }
}

struct Icon {
    background: Weak<Background>,
    online: Arc<AtomicBool>,
}

impl Icon {
    fn control(&self, act: impl FnOnce(&mut Controller)) {
        if let Some(background) = self.background.upgrade() {
            act(&mut background.controller());
            background.redraw();
        }
    }

    fn window(&self, act: impl FnOnce(&Background)) {
        if let Some(background) = self.background.upgrade() {
            act(&background);
        }
    }
}

fn item(label: &str, act: impl Fn(&mut Icon) + Send + 'static) -> MenuItem<Icon> {
    StandardItem {
        label: label.into(),
        activate: Box::new(act),
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "rustbeef".into()
    }

    fn title(&self) -> String {
        "rustbeef".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        const SIZE: usize = 64;
        let mut data = icon::rgba(SIZE);
        for pixel in data.as_chunks_mut::<4>().0 {
            // To ARGB.
            pixel.rotate_right(1);
        }
        vec![ksni::Icon {
            width: SIZE as i32,
            height: SIZE as i32,
            data,
        }]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.window(Background::toggle_window);
    }

    /// The middle mouse button.
    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.control(Controller::toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            item("Show rustbeef", |icon| {
                icon.window(Background::show_window);
            }),
            MenuItem::Separator,
            item("Play / pause", |icon| icon.control(Controller::toggle)),
            item("Previous", |icon| icon.control(Controller::previous)),
            item("Next", |icon| icon.control(Controller::next)),
            MenuItem::Separator,
            item("Quit", |icon| icon.window(Background::quit)),
        ]
    }

    fn watcher_online(&self) {
        self.online.store(true, Relaxed);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.online.store(false, Relaxed);
        // It may come back.
        true
    }
}

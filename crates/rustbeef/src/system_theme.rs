//! Light/dark preference of the Linux desktop.
//!
//! winit does not report the system theme on Linux, so it is read from the XDG
//! desktop portal, which also tells us when it changes. Other platforms report
//! their theme through egui.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use egui::Theme;
use zbus::connection::Builder;
use zbus::export::ordered_stream::OrderedStreamExt;
use zbus::{OwnedVariant, Proxy, Variant};

const APPEARANCE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME: &str = "color-scheme";
const INTERFACE: &str = "org.gnome.desktop.interface";
const GTK_THEME: &str = "gtk-theme";

const UNKNOWN: u8 = 0;
const LIGHT: u8 = 1;
const DARK: u8 = 2;

static CURRENT: AtomicU8 = AtomicU8::new(UNKNOWN);
/// Used to repaint when the desktop theme changes.
static EGUI_CTX: OnceLock<egui::Context> = OnceLock::new();

/// The desktop's theme, or `None` if it is not known (yet).
pub fn current() -> Option<Theme> {
    match CURRENT.load(Ordering::Relaxed) {
        LIGHT => Some(Theme::Light),
        DARK => Some(Theme::Dark),
        _ => None,
    }
}

pub fn set_egui_context(ctx: &egui::Context) {
    let _ = EGUI_CTX.set(ctx.clone());
}

/// Reads the theme and follows its changes in a background thread. Without a
/// session bus or portal the theme just stays unknown.
pub fn start() {
    std::thread::spawn(|| {
        let _ = zbus::block_on(follow(Builder::session()));
    });
}

async fn follow(bus: Builder<'_>) -> zbus::Result<()> {
    let connection = bus.build().await?;
    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .await?;
    // Subscribe first, so that a change right after reading is not missed.
    let mut changes = proxy.receive_signal("SettingChanged").await?;
    update(&proxy).await;
    while let Some(change) = changes.next().await {
        if let Ok((namespace, key, _)) = change
            .body()
            .deserialize::<(String, String, OwnedVariant)>()
            && ((namespace == APPEARANCE && key == COLOR_SCHEME)
                || (namespace == INTERFACE && key == GTK_THEME))
        {
            update(&proxy).await;
        }
    }
    Ok(())
}

async fn update(proxy: &Proxy<'_>) {
    let scheme: Option<OwnedVariant> = proxy.call("Read", &(APPEARANCE, COLOR_SCHEME)).await.ok();
    let scheme = scheme.and_then(|v| match inner(&v) {
        Variant::U32(scheme) => Some(*scheme),
        _ => None,
    });
    let gtk_theme: Option<OwnedVariant> = proxy.call("Read", &(INTERFACE, GTK_THEME)).await.ok();
    let gtk_theme = gtk_theme.and_then(|v| match inner(&v) {
        Variant::Str(name) => Some(name.to_string()),
        _ => None,
    });
    let theme = match resolve(scheme, gtk_theme.as_deref()) {
        Some(Theme::Light) => LIGHT,
        Some(Theme::Dark) => DARK,
        None => UNKNOWN,
    };
    if CURRENT.swap(theme, Ordering::Relaxed) != theme
        && let Some(ctx) = EGUI_CTX.get()
    {
        ctx.request_repaint();
    }
}

/// `Read` wraps its result in one variant more than needed.
fn inner<'a>(value: &'a Variant<'a>) -> &'a Variant<'a> {
    match value {
        Variant::Variant(value) => inner(value),
        value => value,
    }
}

/// `color-scheme` is 1 for dark, 2 for light and 0 for "no preference". Desktops
/// that only have a dark GTK theme report 0, so then the theme's name decides.
fn resolve(color_scheme: Option<u32>, gtk_theme: Option<&str>) -> Option<Theme> {
    match color_scheme {
        Some(1) => Some(Theme::Dark),
        Some(2) => Some(Theme::Light),
        _ => gtk_theme.map(|name| {
            if name.to_lowercase().contains("dark") {
                Theme::Dark
            } else {
                Theme::Light
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_theme() {
        assert_eq!(resolve(Some(1), Some("Adwaita")), Some(Theme::Dark));
        assert_eq!(resolve(Some(2), Some("Adwaita-dark")), Some(Theme::Light));
        assert_eq!(resolve(Some(0), Some("Mint-Y-Dark")), Some(Theme::Dark));
        assert_eq!(resolve(Some(0), Some("Adwaita")), Some(Theme::Light));
        assert_eq!(resolve(None, None), None);
    }

    #[test]
    fn test_unwraps_nested_variants() {
        let nested = Variant::Variant(Box::new(Variant::U32(2)));
        assert_eq!(inner(&nested), &Variant::U32(2));
    }

    /// The settings of a desktop, as far as we ask for them.
    struct Portal(u32);

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl Portal {
        fn read(&self, namespace: &str, key: &str) -> zbus::fdo::Result<Variant<'static>> {
            if (namespace, key) == (APPEARANCE, COLOR_SCHEME) {
                Ok(Variant::Variant(Box::new(Variant::U32(self.0))))
            } else {
                Err(zbus::fdo::Error::Failed("unknown".into()))
            }
        }
    }

    #[test]
    fn follows_the_desktop() {
        let until = |theme| {
            let start = std::time::Instant::now();
            while current() != Some(theme) {
                assert!(start.elapsed().as_secs() < 10, "never {theme:?}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let bus = crate::tests::Bus::start();
        let path = "/org/freedesktop/portal/desktop";
        let portal = bus.connect().name("org.freedesktop.portal.Desktop");
        let portal = zbus::block_on(portal.serve_at(path, Portal(1)).build()).unwrap();
        let ours = bus.connect();
        std::thread::spawn(move || zbus::block_on(follow(ours)));
        until(Theme::Dark);
        for (scheme, theme) in [(2u32, Theme::Light), (1, Theme::Dark)] {
            zbus::block_on(async {
                let settings = portal
                    .object_server()
                    .interface::<_, Portal>(path)
                    .await
                    .unwrap();
                settings.get_mut().await.0 = scheme;
                let change = (APPEARANCE, COLOR_SCHEME, Variant::U32(scheme));
                let interface = "org.freedesktop.portal.Settings";
                portal
                    .emit_signal(None::<&str>, path, interface, "SettingChanged", &change)
                    .await
                    .unwrap();
            });
            until(theme);
        }
    }
}

//! Media keys, and the player controls of the desktop: the MPRIS interface on D-Bus.
//! <https://specifications.freedesktop.org/mpris-spec/latest/>

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use rustbeef_core::{Controller, PlayState, Repeat, m3u};
use zbus::connection::{Builder, Connection};
use zbus::{ObjectPath, OwnedVariant, Variant, block_on, fdo, interface};

use crate::background::{Background, Job};

const NAME: &str = "org.mpris.MediaPlayer2.rustbeef";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const LOOK_EVERY: Duration = Duration::from_millis(200);
/// A position this far from the expected one is a jump.
const JUMP: Duration = Duration::from_millis(700);

/// Without a session bus there are just no media keys.
pub fn start(background: &Arc<Background>) {
    let weak = Arc::downgrade(background);
    std::thread::spawn(move || {
        if let Err(e) = serve(Builder::session(), &weak) {
            eprintln!("rustbeef: no media keys: {e}");
        }
    });
}

/// Returns when the window is closed.
pub fn serve(builder: Builder<'_>, background: &Weak<Background>) -> zbus::Result<()> {
    let builder = builder
        .name(NAME)
        .serve_at(PATH, Root(background.clone()))
        .serve_at(PATH, Remote(background.clone()));
    // Only for short: `block_on` answers calls on this thread, so it must not sleep in there.
    // In between, a thread of zbus answers them.
    let connection = block_on(builder.build())?;
    let mut before = HashMap::new();
    let mut position = Expected::default();
    while let Some(this) = background.upgrade() {
        let controller = this.controller();
        let now = properties(&controller);
        let jumped = position.look(&controller);
        drop(controller);
        drop(this);
        tell(&connection, &before, &now)?;
        if let Some(to) = jumped {
            block_on(connection.emit_signal(None::<&str>, PATH, PLAYER, "Seeked", &(micros(to))))?;
        }
        before = now;
        std::thread::sleep(LOOK_EVERY);
    }
    Ok(())
}

type Properties = HashMap<&'static str, OwnedVariant>;

fn tell(connection: &Connection, before: &Properties, now: &Properties) -> zbus::Result<()> {
    let changed: HashMap<&str, &Variant<'_>> = now
        .iter()
        .filter(|(name, value)| before.get(*name) != Some(value))
        .map(|(name, value)| (*name, &**value))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let interface = "org.freedesktop.DBus.Properties";
    let body = (PLAYER, changed, Vec::<&str>::new());
    block_on(connection.emit_signal(None::<&str>, PATH, interface, "PropertiesChanged", &body))
}

/// Everything that others are told about when it changes.
fn properties(controller: &Controller) -> Properties {
    let any = has_tracks(controller);
    let playing = controller.playing().is_some();
    let mut all: HashMap<&'static str, Variant<'_>> = HashMap::from([
        ("PlaybackStatus", playback_status(controller).into()),
        ("LoopStatus", loop_status(controller).into()),
        ("Shuffle", controller.playlist().shuffle().into()),
        ("Volume", f64::from(controller.volume()).into()),
        ("CanGoNext", any.into()),
        ("CanGoPrevious", any.into()),
        ("CanPlay", (any || playing).into()),
        ("CanPause", playing.into()),
        ("CanSeek", playing.into()),
    ]);
    all.insert("Metadata", Variant::from(metadata(controller)));
    let owned = |(name, value): (_, Variant<'_>)| Some((name, value.try_to_owned().ok()?));
    all.into_iter().filter_map(owned).collect()
}

/// Notices jumps, by whatever they were caused.
#[derive(Default)]
struct Expected {
    track: Option<u64>,
    position: Duration,
    at: Option<Instant>,
}

impl Expected {
    fn look(&mut self, controller: &Controller) -> Option<Duration> {
        let status = controller.status();
        let expected = match self.at {
            Some(at) if status.state == PlayState::Playing => self.position + at.elapsed(),
            _ => self.position,
        };
        let same = self.track == status.track && status.track.is_some();
        let jumped = same && expected.abs_diff(status.position) > JUMP;
        *self = Self {
            track: status.track,
            position: status.position,
            at: Some(Instant::now()),
        };
        jumped.then_some(status.position)
    }
}

fn has_tracks(controller: &Controller) -> bool {
    !controller.playlist().items().is_empty()
}

fn playback_status(controller: &Controller) -> &'static str {
    match controller.status().state {
        PlayState::Playing => "Playing",
        PlayState::Paused => "Paused",
        PlayState::Stopped => "Stopped",
    }
}

fn loop_status(controller: &Controller) -> &'static str {
    match controller.playlist().repeat() {
        Repeat::Off => "None",
        Repeat::One => "Track",
        Repeat::All => "Playlist",
    }
}

fn track_path(id: u64) -> ObjectPath<'static> {
    ObjectPath::from_string_unchecked(format!("/org/rustbeef/track/{id}"))
}

fn metadata(controller: &Controller) -> HashMap<&'static str, Variant<'static>> {
    let Some(item) = controller.playing() else {
        return HashMap::new();
    };
    let mut all = HashMap::from([
        ("mpris:trackid", Variant::from(track_path(item.id))),
        ("xesam:title", item.title.clone().into()),
        ("xesam:url", m3u::to_url(&item.path).into()),
    ]);
    if let Some(length) = item.duration {
        all.insert("mpris:length", micros(length).into());
    }
    if !item.album.is_empty() {
        all.insert("xesam:album", item.album.clone().into());
    }
    for (name, text) in [
        ("xesam:artist", &item.artist),
        ("xesam:albumArtist", &item.album_artist),
        ("xesam:genre", &item.genre),
    ] {
        if !text.is_empty() {
            all.insert(name, vec![text.clone()].into());
        }
    }
    for (name, number) in [
        ("xesam:trackNumber", item.track),
        ("xesam:discNumber", item.disc),
    ] {
        if let Some(number) = number.and_then(|n| i32::try_from(n).ok()) {
            all.insert(name, number.into());
        }
    }
    all
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

fn background(weak: &Weak<Background>) -> fdo::Result<Arc<Background>> {
    weak.upgrade()
        .ok_or_else(|| fdo::Error::Failed("rustbeef is closing".into()))
}

/// The program.
struct Root(Weak<Background>);

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) -> fdo::Result<()> {
        background(&self.0)?.show_window();
        Ok(())
    }

    fn quit(&self) -> fdo::Result<()> {
        background(&self.0)?.quit();
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &'static str {
        "rustbeef"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn desktop_entry(&self) -> &'static str {
        "rustbeef"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<&'static str> {
        vec!["file"]
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<&'static str> {
        vec![
            "audio/mpeg",
            "audio/flac",
            "audio/ogg",
            "audio/wav",
            "audio/mp4",
            "audio/x-m4a",
            "audio/aiff",
            "audio/x-aiff",
            "application/x-cue",
            "audio/x-mpegurl",
        ]
    }
}

/// The playback.
struct Remote(Weak<Background>);

impl Remote {
    fn with<T>(&self, act: impl FnOnce(&mut Controller) -> T) -> fdo::Result<T> {
        let background = background(&self.0)?;
        let result = act(&mut background.controller());
        background.redraw();
        Ok(result)
    }

    fn get<T>(&self, look: impl FnOnce(&Controller) -> T) -> fdo::Result<T> {
        Ok(look(&background(&self.0)?.controller()))
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Remote {
    fn next(&self) -> fdo::Result<()> {
        self.with(Controller::next)
    }

    fn previous(&self) -> fdo::Result<()> {
        self.with(Controller::previous)
    }

    fn pause(&self) -> fdo::Result<()> {
        self.with(Controller::pause)
    }

    fn play_pause(&self) -> fdo::Result<()> {
        self.with(Controller::toggle)
    }

    fn stop(&self) -> fdo::Result<()> {
        self.with(Controller::stop)
    }

    fn play(&self) -> fdo::Result<()> {
        self.with(Controller::resume)
    }

    fn seek(&self, by: i64) -> fdo::Result<()> {
        self.with(|controller| {
            let status = controller.status();
            let by_abs = Duration::from_micros(by.unsigned_abs());
            if by < 0 {
                controller.seek(status.position.saturating_sub(by_abs));
            } else if status
                .duration
                .is_some_and(|end| status.position + by_abs > end)
            {
                // The specification wants this.
                controller.next();
            } else {
                controller.seek(status.position + by_abs);
            }
        })
    }

    fn set_position(&self, track: ObjectPath<'_>, to: i64) -> fdo::Result<()> {
        self.with(|controller| {
            let status = controller.status();
            let current = controller
                .playing()
                .is_some_and(|item| track_path(item.id) == track);
            // Too late, or nonsense: to be ignored.
            if let Ok(to) = u64::try_from(to).map(Duration::from_micros)
                && current
                && status.duration.is_none_or(|end| to <= end)
            {
                controller.seek(to);
            }
        })
    }

    fn open_uri(&self, uri: &str) -> fdo::Result<()> {
        let path = m3u::from_url(uri)
            .ok_or_else(|| fdo::Error::NotSupported("only local files can be played".into()))?;
        background(&self.0)?.send(Job::Add {
            paths: vec![path],
            play: true,
        });
        Ok(())
    }

    #[zbus(property)]
    fn playback_status(&self) -> fdo::Result<&'static str> {
        self.get(playback_status)
    }

    #[zbus(property)]
    fn loop_status(&self) -> fdo::Result<&'static str> {
        self.get(loop_status)
    }

    #[zbus(property)]
    fn set_loop_status(&self, value: &str) -> fdo::Result<()> {
        let repeat = match value {
            "None" => Repeat::Off,
            "Track" => Repeat::One,
            "Playlist" => Repeat::All,
            _ => return Err(fdo::Error::InvalidArgs(value.into())),
        };
        self.with(|controller| controller.set_repeat(repeat))
    }

    #[zbus(property)]
    fn shuffle(&self) -> fdo::Result<bool> {
        self.get(|controller| controller.playlist().shuffle())
    }

    #[zbus(property)]
    fn set_shuffle(&self, value: bool) -> fdo::Result<()> {
        self.with(|controller| controller.set_shuffle(value))
    }

    #[zbus(property)]
    fn volume(&self) -> fdo::Result<f64> {
        self.get(|controller| controller.volume().into())
    }

    #[zbus(property)]
    fn set_volume(&self, value: f64) -> fdo::Result<()> {
        self.with(|controller| controller.set_volume(value as f32))
    }

    #[zbus(property)]
    fn metadata(&self) -> fdo::Result<HashMap<&'static str, Variant<'static>>> {
        self.get(metadata)
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> fdo::Result<i64> {
        self.get(|controller| micros(controller.status().position))
    }

    /// There is only one speed.
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, _value: f64) {}

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> fdo::Result<bool> {
        self.get(has_tracks)
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> fdo::Result<bool> {
        self.get(has_tracks)
    }

    #[zbus(property)]
    fn can_play(&self) -> fdo::Result<bool> {
        self.get(|controller| has_tracks(controller) || controller.playing().is_some())
    }

    #[zbus(property)]
    fn can_pause(&self) -> fdo::Result<bool> {
        self.get(|controller| controller.playing().is_some())
    }

    #[zbus(property)]
    fn can_seek(&self) -> fdo::Result<bool> {
        self.get(|controller| controller.playing().is_some())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use rustbeef_core::{Item, Player};
    use zbus::Proxy;
    use zbus::export::ordered_stream::OrderedStreamExt;

    use super::*;
    use crate::tests::Bus;

    fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "never: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_desktop_controls_the_player() {
        let fixtures = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../rustbeef-core/tests/fixtures"
        );
        let track = |title: &str| Item {
            title: title.into(),
            artist: "Zespół".into(),
            track: Some(7),
            path: format!("{fixtures}/long.ogg").into(),
            duration: Some(Duration::from_secs(20)),
            ..Default::default()
        };
        let mut controller = Controller::new(Player::silent(), None);
        controller.add(vec![track("One"), track("Two")], None);
        let background = Background::start(controller, egui::Context::default(), true);
        let private = Bus::start();
        let server = {
            let (builder, weak) = (private.connect(), Arc::downgrade(&background));
            std::thread::spawn(move || serve(builder, &weak).inspect_err(|e| eprintln!("{e:?}")))
        };
        let client = block_on(private.connect().build()).unwrap();
        let bus = block_on(fdo::DBusProxy::new(&client)).unwrap();
        until("on the bus", || {
            block_on(bus.name_has_owner(NAME.try_into().unwrap())).unwrap()
        });
        // It keeps the properties, and learns about changes from our signals only. So these are
        // tested as well. Nobody is told about the position, it has to be asked for.
        let player: zbus::proxy::Builder<'_, Proxy<'_>> = zbus::proxy::Builder::new(&client);
        let player = player.destination(NAME).path(PATH).interface(PLAYER);
        let player = block_on(player.uncached_properties(&["Position"]).build()).unwrap();
        let state = || block_on(player.get_property::<String>("PlaybackStatus")).unwrap();
        assert_eq!(state(), "Stopped");
        let title = || {
            let all: HashMap<String, OwnedVariant> =
                block_on(player.get_property("Metadata")).unwrap();
            all.get("xesam:title")
                .map(|t| t.to_string())
                .unwrap_or_default()
        };
        let call = |name: &str| block_on(player.call_method(name, &())).map(drop).unwrap();

        call("PlayPause");
        until("playing", || {
            state() == "Playing" && title().contains("One")
        });
        let all: HashMap<String, OwnedVariant> = block_on(player.get_property("Metadata")).unwrap();
        assert_eq!(*all["mpris:length"], Variant::from(20_000_000i64));
        assert_eq!(*all["xesam:artist"], Variant::from(vec!["Zespół"]));
        assert_eq!(*all["xesam:trackNumber"], Variant::from(7i32));
        assert!(all["xesam:url"].to_string().contains("file:///"));

        let mut signals = block_on(player.receive_signal("Seeked")).unwrap();
        let (tell, jumps) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Some(signal) = block_on(signals.next()) {
                let to: i64 = signal.body().deserialize().unwrap();
                if tell.send(to).is_err() {
                    return;
                }
            }
        });
        let position = || block_on(player.get_property::<i64>("Position")).unwrap();
        block_on(player.call_method("Seek", &(8_000_000i64))).unwrap();
        // On a busy computer the playback itself can jump a little, which is told as well.
        until("told about the jump", || {
            jumps
                .try_iter()
                .any(|to| (8_000_000..10_000_000).contains(&to))
        });
        let id = |n: u64| {
            let id = background.controller().playlist().items()[n as usize].id;
            track_path(id)
        };
        block_on(player.call_method("SetPosition", &(id(1), 15_000_000i64))).unwrap();
        assert!(position() < 12_000_000);
        block_on(player.call_method("SetPosition", &(id(0), 15_000_000i64))).unwrap();
        until("jumped", || position() >= 15_000_000);

        call("Next");
        until("next", || title().contains("Two"));
        call("Pause");
        call("Pause");
        until("paused", || state() == "Paused");
        call("Play");
        call("Play");
        until("on again", || state() == "Playing");
        call("Stop");
        until("stopped", || state() == "Stopped" && title().is_empty());

        block_on(player.set_property("LoopStatus", "Track")).unwrap();
        block_on(player.set_property("Shuffle", true)).unwrap();
        block_on(player.set_property("Volume", 0.25f64)).unwrap();
        assert!(block_on(player.set_property("LoopStatus", "Sideways")).is_err());
        {
            let controller = background.controller();
            assert_eq!(controller.playlist().repeat(), Repeat::One);
            assert!(controller.playlist().shuffle());
            assert_eq!(controller.volume(), 0.25);
        }

        let url = m3u::to_url(format!("{fixtures}/tagged.flac").as_ref());
        block_on(player.call_method("OpenUri", &(url))).unwrap();
        until("opened", || title().contains("Zażółć"));
        assert!(block_on(player.call_method("OpenUri", &("http://example.org/a.mp3"))).is_err());

        drop(background);
        server.join().unwrap().unwrap();
    }
}

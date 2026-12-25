//! Remembers the playlist and where it was playing.
//!
//! Two files, because the playlist can be large and rarely changes, while the position always
//! does.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ReplayGainMode;
use crate::playlist::{Item, Repeat};

/// A device that is opened directly can be far louder than the desktop has it.
pub(crate) const CAREFUL_VOLUME: f32 = 0.3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Index of the current track in the playlist.
    pub current: Option<usize>,
    pub position: Duration,
    pub volume: f32,
    /// What it goes back to when the sound is turned on again.
    pub loud: f32,
    /// The last volume of every output, by the name of the device. The sound server has none.
    pub volumes: BTreeMap<String, f32>,
    pub repeat: Repeat,
    pub shuffle: bool,
    /// Opened directly, instead of using the sound server.
    pub device: Option<String>,
    pub replay_gain: ReplayGainMode,
    /// Do not add tracks that are in the playlist already.
    pub skip_duplicates: bool,
    /// Files that are opened are only added, not played.
    pub enqueue: bool,
    /// Show an icon in the system tray, and hide the window there when it is closed.
    pub tray: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            current: None,
            position: Duration::ZERO,
            volume: 1.0,
            loud: CAREFUL_VOLUME,
            volumes: BTreeMap::new(),
            repeat: Repeat::Off,
            shuffle: false,
            device: None,
            replay_gain: ReplayGainMode::Off,
            skip_duplicates: true,
            enqueue: false,
            tray: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `~/.local/state/rustbeef`, or wherever the user wants such files. None without a home.
    pub fn in_home() -> Option<Self> {
        let absolute = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let base = absolute("XDG_STATE_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))?;
        Some(Self::new(base.join("rustbeef")))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What is wrong with the file, if anything, is added to `problems`.
    pub fn load_state(&self, problems: &mut Vec<String>) -> State {
        self.load("state.json", "settings", problems)
    }

    pub fn load_playlist(&self, problems: &mut Vec<String>) -> Vec<Item> {
        self.load("playlist.json", "playlist", problems)
    }

    /// Only looks, before the window is there. Whoever loads the state deals with a damaged one.
    pub fn wants_tray(&self) -> bool {
        let state = fs::read(self.dir.join("state.json")).ok();
        let state = state.and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok());
        state.unwrap_or_default().tray
    }

    pub fn save_state(&self, state: &State) -> io::Result<()> {
        self.save("state.json", state)
    }

    pub fn save_playlist(&self, items: &[Item]) -> io::Result<()> {
        self.save("playlist.json", items)
    }

    fn load<T: DeserializeOwned + Default>(
        &self,
        name: &str,
        what: &str,
        problems: &mut Vec<String>,
    ) -> T {
        let path = self.dir.join(name);
        let error = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(value) => return value,
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => return T::default(),
            Err(e) => e.to_string(),
        };
        // Do not overwrite what someone may want to repair, nor an older one of these.
        let aside = (1..)
            .map(|n| match n {
                1 => self.dir.join(format!("{name}.broken")),
                n => self.dir.join(format!("{name}.broken.{n}")),
            })
            .find(|aside| fs::symlink_metadata(aside).is_err());
        let kept = aside.filter(|aside| fs::rename(&path, aside).is_ok());
        let kept = kept.map(|aside| format!(" It was kept as {}.", aside.display()));
        problems.push(format!(
            "The saved {what} could not be read: {error}.{}",
            kept.unwrap_or_default()
        ));
        T::default()
    }

    fn save<T: Serialize + ?Sized>(&self, name: &str, value: &T) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_atomically(&self.dir.join(name), &serde_json::to_vec(value)?)
    }
}

/// Something to write, or nothing if it has not changed.
#[derive(Default)]
struct Job {
    state: Option<State>,
    playlist: Option<Vec<Item>>,
    /// Told when it is done.
    done: Option<Sender<()>>,
}

/// Writes on a thread of its own, because a slow disk must not hold up the window.
pub(crate) struct Saver {
    jobs: Sender<Job>,
    failures: Receiver<io::Error>,
}

impl Saver {
    pub fn new(store: Store) -> Self {
        let (jobs, todo) = channel::<Job>();
        let (failed, failures) = channel();
        std::thread::spawn(move || {
            // What could not be saved is tried again with the next job.
            let (mut playlist, mut state) = (None, None);
            let mut failing = false;
            while let Ok(job) = todo.recv() {
                let mut waiting = Vec::new();
                // If the disk is slow, only the last of several counts.
                for newer in std::iter::once(job).chain(todo.try_iter()) {
                    state = newer.state.or(state);
                    playlist = newer.playlist.or(playlist);
                    waiting.extend(newer.done);
                }
                let mut error = None;
                if let Some(items) = &playlist {
                    match store.save_playlist(items) {
                        Ok(()) => playlist = None,
                        Err(e) => error = Some(e),
                    }
                }
                if let Some(now) = &state {
                    match store.save_state(now) {
                        Ok(()) => state = None,
                        Err(e) => error = error.or(Some(e)),
                    }
                }
                // Told once, not at every try.
                let first = !std::mem::replace(&mut failing, error.is_some());
                if let Some(e) = error.filter(|_| first) {
                    let _ = failed.send(e);
                }
                for done in waiting {
                    let _ = done.send(());
                }
            }
        });
        Self { jobs, failures }
    }

    /// Without anything new, only tries again what has failed before.
    pub fn save(&self, state: Option<State>, playlist: Option<Vec<Item>>) {
        let _ = self.jobs.send(Job {
            state,
            playlist,
            done: None,
        });
    }

    /// Returns when everything is on the disk.
    pub fn wait(&self) {
        let (done, wait) = channel();
        let _ = self.jobs.send(Job {
            done: Some(done),
            ..Default::default()
        });
        let _ = wait.recv();
    }

    pub fn failure(&self) -> Option<io::Error> {
        self.failures.try_recv().ok()
    }
}

/// Leaves either the old or the new file, never half of one. Its permissions stay.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // Keep a link a link.
    let path = &path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let old = fs::metadata(path).ok().map(|m| m.permissions());
    if old.as_ref().is_some_and(fs::Permissions::readonly) {
        let kind = io::ErrorKind::PermissionDenied;
        return Err(io::Error::new(kind, "the file is read-only"));
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temporary = path.with_file_name(name);
    let result = File::create(&temporary).and_then(|mut file| {
        file.write_all(bytes)?;
        if let Some(old) = old {
            file.set_permissions(old)?;
        }
        file.sync_all()?;
        fs::rename(&temporary, path)
    });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Names of files need not be valid text, but JSON has to be.
pub(crate) mod path {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    pub(super) enum Name {
        Text(String),
        Bytes(Vec<u8>),
    }

    impl From<&Path> for Name {
        fn from(path: &Path) -> Self {
            match path.to_str() {
                Some(text) => Self::Text(text.to_owned()),
                None => Self::Bytes(path.as_os_str().as_bytes().to_vec()),
            }
        }
    }

    impl From<Name> for PathBuf {
        fn from(name: Name) -> Self {
            match name {
                Name::Text(text) => text.into(),
                Name::Bytes(bytes) => OsString::from_vec(bytes).into(),
            }
        }
    }

    pub fn serialize<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
        Name::from(path).serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<PathBuf, D::Error> {
        Name::deserialize(from).map(PathBuf::from)
    }
}

pub(crate) mod optional_path {
    use std::path::PathBuf;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::path::Name;

    pub fn serialize<S: Serializer>(path: &Option<PathBuf>, to: S) -> Result<S::Ok, S::Error> {
        path.as_deref().map(Name::from).serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<Name>::deserialize(from)?.map(PathBuf::from))
    }
}

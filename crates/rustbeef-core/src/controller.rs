//! The playlist and the player together: everything a user interface needs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use crate::ReplayGainMode;
use crate::decode::Decoder;
use crate::player::{Event, PlayState, Player, Status};
use crate::playlist::{Column, Item, Playlist, Repeat};
use crate::store::{CAREFUL_VOLUME, Saver, State, Store};

/// "Previous" goes to the start of the track when more than this has been played.
const RESTART_AFTER: Duration = Duration::from_secs(3);
/// Below this, a volume is not worth going back to: the slider only passes there on its way to 0.
const AUDIBLE: f32 = 0.1;
const SAVE_EVERY: Duration = Duration::from_secs(10);
/// After so many tracks in a row that cannot be played, the drive with the music is likely gone.
const GIVE_UP_AFTER: usize = 20;

pub struct Controller {
    player: Player,
    playlist: Playlist,
    /// What is heard. It may have been removed from the playlist since.
    playing: Option<Item>,
    /// The last track the player reported.
    heard: Option<u64>,
    /// Off after a stop, and while a restored track waits: errors must not start anything then.
    active: bool,
    /// Where the current track was started.
    started_at: Duration,
    /// Where a restored track goes on once its file is there again.
    resume_at: Option<(u64, Duration)>,
    /// Tracks that failed since the last one that was heard.
    failed_in_a_row: Vec<u64>,
    /// Other tracks that failed. Their files may come back.
    failed_before: HashSet<u64>,
    /// Told which of them can be opened again.
    looking: Option<Receiver<Vec<u64>>>,
    volume: f32,
    /// Before it was muted.
    loud: f32,
    /// Of the other outputs, by device.
    volumes: BTreeMap<String, f32>,
    device: Option<String>,
    replay_gain: ReplayGainMode,
    skip_duplicates: bool,
    enqueue: bool,
    tray: bool,
    saver: Option<Saver>,
    saved_state: Option<State>,
    saved_at: Instant,
    playlist_changed: bool,
    messages: Vec<String>,
}

impl Controller {
    /// Restores the last session from the store, paused.
    pub fn new(player: Player, store: Option<Store>) -> Self {
        let mut messages = Vec::new();
        let (state, items) = match &store {
            Some(store) => (
                store.load_state(&mut messages),
                store.load_playlist(&mut messages),
            ),
            None => Default::default(),
        };
        let mut playlist = Playlist::default();
        let ids = playlist.insert(items, None);
        playlist.set_repeat(state.repeat);
        let mut this = Self {
            player,
            playlist,
            playing: None,
            heard: None,
            active: false,
            started_at: Duration::ZERO,
            resume_at: None,
            failed_in_a_row: Vec::new(),
            failed_before: HashSet::new(),
            looking: None,
            volume: 1.0,
            loud: state.loud.clamp(0.0, 1.0),
            volumes: state.volumes,
            device: None,
            replay_gain: state.replay_gain,
            skip_duplicates: state.skip_duplicates,
            enqueue: state.enqueue,
            tray: state.tray,
            saver: store.map(Saver::new),
            saved_state: None,
            saved_at: Instant::now(),
            playlist_changed: false,
            messages,
        };
        this.set_volume(state.volume);
        this.player.set_replay_gain(this.replay_gain);
        if state.device.is_some() {
            this.player.set_device(state.device.clone(), this.volume);
            this.device = state.device;
        }
        if let Some(&id) = state.current.and_then(|i| ids.get(i)) {
            this.start(id, state.position, true);
        }
        this.playlist.set_shuffle(state.shuffle);
        this.update_next();
        this
    }

    pub fn playlist(&self) -> &Playlist {
        &self.playlist
    }

    pub fn playing(&self) -> Option<&Item> {
        self.playing.as_ref()
    }

    pub fn status(&self) -> Status {
        self.player.status()
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Things to tell the user, each only once.
    pub fn take_messages(&mut self) -> Vec<String> {
        std::mem::take(&mut self.messages)
    }

    /// Call this several times a second.
    pub fn update(&mut self) {
        while let Ok(event) = self.player.events().try_recv() {
            match event {
                // The events of the player can be older than the last command it got.
                Event::Started(_) if self.playing.is_none() => {}
                Event::Started(id) => {
                    self.heard = Some(id);
                    self.playlist.set_current(id);
                    if let Some(item) = self.playlist.get(id) {
                        self.playing = Some(item.clone());
                    }
                    self.failed_before.extend(self.failed_in_a_row.drain(..));
                    self.look_for_failed();
                    self.update_next();
                }
                Event::Finished => {
                    // Something may have been added at the last moment.
                    if self.playing.as_ref().map(|item| item.id) == self.heard {
                        self.go_on();
                    }
                }
                Event::CannotPlay(id, e) => {
                    self.failed(id, &e);
                    if self.playing.as_ref().is_some_and(|item| item.id == id) {
                        if self.started_at > Duration::ZERO {
                            // It waits for its file, so that the place in it is not lost.
                            self.resume_at = Some((id, self.started_at));
                            self.active = false;
                            self.playing = None;
                        } else {
                            self.go_on();
                        }
                    }
                }
                Event::TrackError(id, e) => {
                    self.failed(id, &e);
                    self.update_next();
                }
                Event::OutputError(e) => self.messages.push(e),
            }
        }
        self.take_found();
        if self.saved_at.elapsed() >= SAVE_EVERY || self.playlist_changed {
            self.save_soon();
        }
        if let Some(e) = self.saver.as_ref().and_then(Saver::failure) {
            self.messages
                .push(format!("The playlist could not be saved: {e}"));
        }
    }

    fn failed(&mut self, id: u64, error: &str) {
        // It may have been tried twice before the player heard of it.
        if let Some(item) = self.playlist.get(id).filter(|item| !item.failed) {
            self.messages
                .push(format!("{}: {error}", item.path.display()));
        }
        self.playlist.set_failed(id, true);
        if !self.failed_in_a_row.contains(&id) {
            self.failed_in_a_row.push(id);
        }
    }

    fn gives_up(&self) -> bool {
        self.failed_in_a_row.len() >= GIVE_UP_AFTER
    }

    /// Looks on a thread which failed tracks can be opened again: a drive may be back.
    fn look_for_failed(&mut self) {
        if self.failed_before.is_empty() || self.looking.is_some() {
            return;
        }
        let ids = std::mem::take(&mut self.failed_before);
        let items = self.playlist.items().iter();
        let failed: Vec<(u64, PathBuf)> = items
            .filter(|item| item.failed && ids.contains(&item.id))
            .map(|item| (item.id, item.path.clone()))
            .collect();
        self.failed_before = failed.iter().map(|(id, _)| *id).collect();
        let (tell, looking) = channel();
        self.looking = Some(looking);
        std::thread::spawn(move || {
            let found = failed.into_iter();
            let found = found.filter(|(_, path)| Decoder::open(path).is_ok());
            let _ = tell.send(found.map(|(id, _)| id).collect());
        });
    }

    fn take_found(&mut self) {
        let found = match self.looking.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(found) => found.unwrap_or_default(),
        };
        self.looking = None;
        for id in &found {
            self.failed_before.remove(id);
            self.playlist.set_failed(*id, false);
        }
        if !found.is_empty() {
            self.update_next();
        }
    }

    fn go_on(&mut self) {
        let next = self.playlist.next_after_end();
        if let Some(id) = next
            && self.active
            && !self.gives_up()
        {
            return self.start(id, Duration::ZERO, false);
        }
        if self.active && self.gives_up() {
            self.messages.push(format!(
                "Stopped, because {GIVE_UP_AFTER} tracks in a row could not be played. \
                 Is the drive with the music connected?"
            ));
        }
        // Back to where the trouble began.
        if let Some(&first) = self.failed_in_a_row.first()
            && let Some(current) = self.playlist.current()
            && self.failed_in_a_row.contains(&current)
        {
            self.playlist.set_current(first);
        }
        self.playing = None;
        self.started_at = Duration::ZERO;
    }

    fn start(&mut self, id: u64, at: Duration, paused: bool) {
        let Some(item) = self.playlist.get(id).cloned() else {
            return;
        };
        if paused {
            self.player.load_paused(item.to_track(), at);
        } else {
            self.player.play(item.to_track());
        }
        self.active = !paused;
        self.started_at = at;
        self.resume_at = None;
        self.playlist.set_current(id);
        self.playing = Some(item);
        self.update_next();
    }

    fn update_next(&mut self) {
        let next = self.playlist.next_after_end();
        let track = next
            .filter(|_| !self.gives_up())
            .and_then(|id| self.playlist.get(id))
            .map(Item::to_track);
        self.player.set_next(track);
    }

    pub fn play(&mut self, id: u64) {
        self.try_again(id);
        self.start(id, Duration::ZERO, false);
    }

    /// Someone asks for this track, whatever has failed before.
    fn try_again(&mut self, id: u64) {
        self.failed_before.extend(self.failed_in_a_row.drain(..));
        self.failed_before.remove(&id);
        self.playlist.set_failed(id, false);
    }

    /// The current track, if it still waits for its file.
    fn waiting(&self) -> Option<(u64, Duration)> {
        self.resume_at
            .filter(|(id, _)| self.playlist.current() == Some(*id))
    }

    /// Pauses, goes on, or starts at the current or the first track.
    pub fn toggle(&mut self) {
        match self.status().state {
            PlayState::Playing => self.player.pause(),
            PlayState::Paused => {
                self.active = true;
                self.player.resume();
            }
            PlayState::Stopped => {
                if let Some((id, at)) = self.waiting() {
                    self.try_again(id);
                    self.start(id, at, true);
                    self.active = true;
                    self.player.resume();
                } else if let Some(id) = self
                    .playlist
                    .current()
                    .or_else(|| self.playlist.next_track())
                {
                    self.play(id);
                }
            }
        }
    }

    pub fn pause(&mut self) {
        self.player.pause();
    }

    /// Like [`Self::toggle`], but never pauses.
    pub fn resume(&mut self) {
        if self.playing.is_none() {
            return self.toggle();
        }
        self.active = true;
        self.player.resume();
    }

    pub fn stop(&mut self) {
        self.player.stop();
        self.resume_at = None;
        self.playing = None;
        self.active = false;
        self.started_at = Duration::ZERO;
    }

    pub fn next(&mut self) {
        let failed = |id: &u64| self.playlist.get(*id).is_some_and(|item| item.failed);
        let current = self.playlist.current().filter(failed);
        // If nothing else is left, a failed one may work again.
        if let Some(id) = self.playlist.next_track().or(current) {
            self.play(id);
        }
    }

    pub fn previous(&mut self) {
        let status = self.status();
        let started = status.state != PlayState::Stopped;
        if started && status.position > RESTART_AFTER {
            return self.seek(Duration::ZERO);
        }
        match self.playlist.previous() {
            Some(id) => self.play(id),
            None if started => self.seek(Duration::ZERO),
            None => {}
        }
    }

    pub fn seek(&self, to: Duration) {
        self.player.seek(to);
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.keep_volume(volume);
        self.player.set_volume(self.volume);
    }

    fn keep_volume(&mut self, volume: f32) {
        // Other programs can send anything, and nonsense must not be loud.
        if !volume.is_finite() {
            return;
        }
        self.volume = match volume {
            // Steps do not add up exactly, but only 0 is silent and only 1 changes nothing.
            v if v < 0.0005 => 0.0,
            v if v < 0.9995 => v,
            _ => 1.0,
        };
        if self.volume >= AUDIBLE {
            self.loud = self.volume;
        }
    }

    /// Off, or back to where it was.
    pub fn toggle_mute(&mut self) {
        if self.volume > 0.0 {
            self.loud = self.volume;
            self.set_volume(0.0);
        } else {
            self.set_volume(self.loud.max(0.01));
        }
    }

    /// The device that is opened directly, or None for the sound server.
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// Every output has its own volume. It is low for a new device, because nothing else may
    /// turn it down any more.
    pub fn set_device(&mut self, device: Option<String>) {
        if self.device == device {
            return;
        }
        let muted = self.volume == 0.0;
        let now = if muted { self.loud } else { self.volume };
        let old = std::mem::replace(&mut self.device, device.clone());
        self.volumes.insert(old.unwrap_or_default(), now);
        let known = self.volumes.get(device.as_deref().unwrap_or_default());
        self.loud = match known {
            Some(volume) => volume.clamp(0.0, 1.0),
            None if device.is_some() => now.min(CAREFUL_VOLUME),
            None => now,
        };
        if !muted {
            self.keep_volume(self.loud);
        }
        self.player.set_device(device, self.volume);
    }

    pub fn replay_gain(&self) -> ReplayGainMode {
        self.replay_gain
    }

    pub fn set_replay_gain(&mut self, mode: ReplayGainMode) {
        if self.replay_gain != mode {
            self.replay_gain = mode;
            self.player.set_replay_gain(mode);
        }
    }

    pub fn skip_duplicates(&self) -> bool {
        self.skip_duplicates
    }

    /// Only for what is added from now on.
    pub fn set_skip_duplicates(&mut self, skip: bool) {
        self.skip_duplicates = skip;
    }

    /// Files that are opened from outside are only added, not played.
    pub fn enqueue(&self) -> bool {
        self.enqueue
    }

    pub fn set_enqueue(&mut self, enqueue: bool) {
        self.enqueue = enqueue;
    }

    /// The program has an icon in the system tray, and closing the window only hides it.
    pub fn tray(&self) -> bool {
        self.tray
    }

    pub fn set_tray(&mut self, tray: bool) {
        self.tray = tray;
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.playlist.set_repeat(repeat);
        self.update_next();
    }

    pub fn set_shuffle(&mut self, shuffle: bool) {
        self.playlist.set_shuffle(shuffle);
        self.update_next();
    }

    /// Adds items before the one at `at`, or at the end. Returns their ids.
    pub fn add(&mut self, items: Vec<Item>, at: Option<usize>) -> Vec<u64> {
        let ids = self.playlist.insert(items, at);
        self.changed();
        ids
    }

    /// Adds items at the end, but none twice if duplicates are skipped. Returns the id of the
    /// first one, which may have been in the playlist before.
    pub fn add_new(&mut self, mut items: Vec<Item>, folders: &Folders) -> Option<u64> {
        if !self.skip_duplicates {
            return self.add(items, None).first().copied();
        }
        let mut known = Known {
            places: HashMap::new(),
            folders,
        };
        for item in self.playlist.items() {
            known.insert(item);
        }
        let there = items.first().and_then(|item| known.find(item));
        items.retain(|item| {
            let new = known.find(item).is_none();
            if new {
                known.insert(item);
            }
            new
        });
        if items.is_empty() {
            return there;
        }
        let ids = self.add(items, None);
        there.or(ids.first().copied())
    }

    /// The music goes on, even if its track is removed.
    pub fn remove(&mut self, ids: &HashSet<u64>) {
        self.playlist.remove(ids);
        self.changed();
    }

    pub fn clear(&mut self) {
        self.playlist.clear();
        self.changed();
    }

    pub fn move_to(&mut self, ids: &HashSet<u64>, to: usize) {
        self.playlist.move_to(ids, to);
        self.changed();
    }

    /// These are played after the current track.
    pub fn play_next(&mut self, ids: &HashSet<u64>) {
        self.failed_before.extend(self.failed_in_a_row.drain(..));
        self.playlist.play_next(ids);
        self.changed();
    }

    pub fn sort(&mut self, column: Column, descending: bool) {
        self.playlist.sort(column, descending);
        self.changed();
    }

    fn changed(&mut self) {
        self.playlist_changed = true;
        self.update_next();
    }

    /// Writes what has changed. Also done from time to time, and when dropped.
    pub fn save(&mut self) {
        self.save_soon();
        if let Some(saver) = &self.saver {
            saver.wait();
        }
    }

    fn save_soon(&mut self) {
        self.saved_at = Instant::now();
        let Some(saver) = &self.saver else { return };
        let status = self.status();
        let position = match self.playlist.current() {
            None => Duration::ZERO,
            Some(_) if let Some((_, at)) = self.waiting() => at,
            // The player may not have got to it yet.
            current if status.track != current => self.started_at,
            _ => status.position,
        };
        let state = State {
            current: self
                .playlist
                .current()
                .and_then(|id| self.playlist.index_of(id)),
            position,
            volume: self.volume,
            loud: self.loud,
            volumes: self.volumes.clone(),
            repeat: self.playlist.repeat(),
            shuffle: self.playlist.shuffle(),
            device: self.device.clone(),
            replay_gain: self.replay_gain,
            skip_duplicates: self.skip_duplicates,
            enqueue: self.enqueue,
            tray: self.tray,
        };
        let playlist = self
            .playlist_changed
            .then(|| self.playlist.items().to_vec());
        let changed = self.saved_state.as_ref() != Some(&state);
        saver.save(changed.then(|| state.clone()), playlist);
        self.playlist_changed = false;
        self.saved_state = Some(state);
    }
}

/// A file, and the part of it that is played: the tracks of a cue sheet can share one file.
type Place = (PathBuf, u64, Option<u64>);

/// Tracks by their place. A copy of a file in another folder is another track.
struct Known<'a> {
    places: HashMap<Place, u64>,
    folders: &'a Folders,
}

/// Folders and what they really are, if they can be reached in several ways. Asking the disk for
/// that can take long, so it is done before the controller is needed.
#[derive(Default)]
pub struct Folders(HashMap<PathBuf, PathBuf>);

impl Folders {
    /// The folders of these items.
    pub fn of(items: &[Item]) -> HashSet<PathBuf> {
        let folders = items.iter().filter_map(|item| item.path.parent());
        folders.map(PathBuf::from).collect()
    }

    /// Asks the disk.
    pub fn look_up(folders: HashSet<PathBuf>) -> Self {
        let real = |folder: PathBuf| Some((folder.clone(), folder.canonicalize().ok()?));
        Self(folders.into_iter().filter_map(real).collect())
    }
}

impl Known<'_> {
    fn insert(&mut self, item: &Item) {
        let place = self.place(item);
        self.places.entry(place).or_insert(item.id);
    }

    fn find(&self, item: &Item) -> Option<u64> {
        let place = self.place(item);
        self.places.get(&place).copied()
    }

    /// The same for a folder that was reached in another way.
    fn place(&self, item: &Item) -> Place {
        let path = match (item.path.parent(), item.path.file_name()) {
            (Some(folder), Some(name)) => {
                let real = self.folders.0.get(folder);
                real.map_or(folder, PathBuf::as_path).join(name)
            }
            _ => item.path.clone(),
        };
        (path, item.start, item.end)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::player::tests::{FakeState, fake_player, fixture, pull};

    struct Rig {
        controller: Controller,
        output: Arc<Mutex<FakeState>>,
    }

    fn rig(store: Option<Store>) -> Rig {
        let (player, output) = fake_player(44_100);
        Rig {
            controller: Controller::new(player, store),
            output,
        }
    }

    impl Rig {
        fn add_new(&mut self, items: Vec<Item>) -> Option<u64> {
            let mut folders = Folders::of(self.controller.playlist().items());
            folders.extend(Folders::of(&items));
            self.controller.add_new(items, &Folders::look_up(folders))
        }

        fn sync(&mut self) {
            // The player does something, the controller answers, and the player does that.
            for _ in 0..3 {
                self.controller.player.sync();
                self.controller.update();
            }
        }

        /// Titles in the order they are heard, until nothing plays or `limit` were heard.
        fn listen(&mut self, limit: usize) -> Vec<String> {
            let mut heard: Vec<(u64, String)> = Vec::new();
            for _ in 0..20_000 {
                self.sync();
                let status = self.controller.status();
                if status.state != PlayState::Playing || heard.len() > limit {
                    break;
                }
                if let (Some(id), Some(item)) = (status.track, self.controller.playing())
                    && id == item.id
                    && heard.last().is_none_or(|(last, _)| *last != id)
                {
                    heard.push((id, item.title.clone()));
                }
                pull(&self.output);
            }
            heard
                .into_iter()
                .take(limit)
                .map(|(_, title)| title)
                .collect()
        }
    }

    /// A piece of 0.2 seconds.
    fn piece(title: &str) -> Item {
        Item {
            title: title.into(),
            path: fixture("full.flac"),
            end: Some(15),
            ..Default::default()
        }
    }

    fn missing(title: &str) -> Item {
        Item {
            title: title.into(),
            path: "/does/not/exist.flac".into(),
            ..Default::default()
        }
    }

    fn pieces(titles: &[&str]) -> Vec<Item> {
        titles.iter().map(|t| piece(t)).collect()
    }

    fn set(ids: &[u64]) -> HashSet<u64> {
        ids.iter().copied().collect()
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            Self(std::env::temp_dir().join(format!("rustbeef-{name}-{}", std::process::id())))
        }

        fn store(&self) -> Option<Store> {
            Some(Store::new(&self.0))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn plays_the_list_to_its_end() {
        let mut rig = rig(None);
        rig.controller.add(pieces(&["a", "b", "c"]), None);
        rig.controller.toggle();
        assert_eq!(rig.listen(10), ["a", "b", "c"]);
        assert_eq!(rig.controller.status().state, PlayState::Stopped);
        assert!(rig.controller.playing().is_none());
        // Space plays again, from where it ended.
        rig.controller.toggle();
        assert_eq!(rig.listen(10), ["c"]);
    }

    #[test]
    fn the_same_track_is_added_once() {
        let mut rig = rig(None);
        let part = |title: &str, start| Item {
            start,
            ..piece(title)
        };
        let first = rig.add_new(vec![piece("a")]).unwrap();
        assert_eq!(rig.add_new(vec![piece("a")]), Some(first));
        // The same file by another way, and twice at once.
        let mut other_way = piece("a");
        other_way.path = fixture("../fixtures/full.flac");
        let again = rig.add_new(vec![other_way, part("b", 5), part("b", 5)]);
        assert_eq!(again, Some(first));
        // A new one before a known one.
        let new = rig.add_new(vec![part("c", 6), piece("a")]);
        let titles = |rig: &Rig| -> Vec<String> {
            let items = rig.controller.playlist().items();
            items.iter().map(|item| item.title.clone()).collect()
        };
        assert_eq!(titles(&rig), ["a", "b", "c"]);
        assert_eq!(new, Some(rig.controller.playlist().items()[2].id));
        assert_eq!(rig.add_new(vec![]), None);

        rig.controller.set_skip_duplicates(false);
        let new = rig.add_new(vec![piece("a")]);
        assert_eq!(titles(&rig), ["a", "b", "c", "a"]);
        assert_ne!(new, Some(first));
    }

    #[test]
    fn only_the_path_tells_what_is_a_duplicate() {
        let dir = Dir::new("copies");
        let copy = |folder: &str| {
            let folder = dir.0.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("tagged.flac");
            std::fs::copy(fixture("tagged.flac"), &path).unwrap();
            path
        };
        let read = |path: &PathBuf| crate::scan(std::slice::from_ref(path)).items;
        let (one, two) = (copy("one"), copy("two"));
        rig(dir.store()).add_new(read(&one)).unwrap();
        // Also after a restart.
        let mut rig = rig(dir.store());
        let first = rig.controller.playlist().items()[0].id;
        assert_eq!(rig.add_new(read(&one)), Some(first));
        assert_eq!(rig.controller.playlist().items().len(), 1);
        assert_ne!(rig.add_new(read(&two)), Some(first));
        assert_eq!(rig.controller.playlist().items().len(), 2);
    }

    #[test]
    fn muting_never_ends_louder_than_before() {
        let dir = Dir::new("mute");
        let device = Some("hw:CARD=DAC,DEV=0".to_owned());
        {
            let mut rig = rig(dir.store());
            let c = &mut rig.controller;
            assert_eq!(c.volume(), 1.0);
            c.toggle_mute();
            c.set_device(device.clone());
            assert_eq!(c.volume(), 0.0);
            c.toggle_mute();
            assert_eq!(c.volume(), 0.3);
            c.set_volume(0.05);
            c.toggle_mute();
            c.toggle_mute();
            assert_eq!(c.volume(), 0.05);
            // Dragged down to nothing.
            for volume in [0.6, 0.3, 0.12, 0.02, 0.0] {
                c.set_volume(volume);
            }
            c.toggle_mute();
            assert_eq!(c.volume(), 0.12);
            c.set_volume(0.4);
            c.toggle_mute();
        }
        // Also after a restart.
        let mut rig = rig(dir.store());
        assert_eq!(rig.controller.volume(), 0.0);
        rig.controller.toggle_mute();
        assert_eq!(rig.controller.volume(), 0.4);
    }

    #[test]
    fn every_output_has_its_own_volume() {
        let dir = Dir::new("volumes");
        let (one, two) = (Some("one".to_owned()), Some("two".to_owned()));
        {
            let mut rig = rig(dir.store());
            let c = &mut rig.controller;
            c.set_volume(0.8);
            c.set_device(one.clone());
            assert_eq!(c.volume(), 0.3);
            c.set_volume(1.0);
            c.set_device(None);
            assert_eq!(c.volume(), 0.8);
        }
        let mut rig = rig(dir.store());
        let c = &mut rig.controller;
        c.set_device(one);
        assert_eq!(c.volume(), 1.0);
        c.set_device(two);
        assert_eq!(c.volume(), 0.3);
        // Nonsense from another program changes nothing.
        for nonsense in [f32::NAN, f32::INFINITY] {
            c.set_volume(nonsense);
            assert_eq!(c.volume(), 0.3);
        }
        for _ in 0..20 {
            c.set_volume(c.volume() - 0.05);
        }
        assert_eq!(c.volume(), 0.0);
    }

    #[test]
    fn next_previous_and_stop() {
        let mut rig = rig(None);
        let ids = rig.controller.add(pieces(&["a", "b", "c"]), None);
        rig.controller.play(ids[0]);
        rig.controller.next();
        rig.sync();
        assert_eq!(rig.controller.status().track, Some(ids[1]));
        rig.controller.previous();
        rig.sync();
        assert_eq!(rig.controller.status().track, Some(ids[0]));
        rig.controller.stop();
        rig.sync();
        assert_eq!(rig.controller.status().state, PlayState::Stopped);
        assert!(rig.controller.playing().is_none());
    }

    #[test]
    fn changes_to_the_list_change_what_is_next() {
        let mut rig = rig(None);
        let ids = rig.controller.add(pieces(&["a", "b", "c", "d"]), None);
        rig.controller.play(ids[0]);
        rig.sync();
        rig.controller.move_to(&set(&[ids[3]]), 1);
        rig.sync();
        rig.controller.remove(&set(&[ids[1]]));
        assert_eq!(rig.listen(10), ["a", "d", "c"]);
    }

    #[test]
    fn play_next() {
        for shuffle in [false, true] {
            let mut rig = rig(None);
            let ids = rig.controller.add(pieces(&["a", "b", "c", "d", "e"]), None);
            rig.controller.play(ids[1]);
            rig.controller.set_shuffle(shuffle);
            rig.sync();
            // The current one stays, even if it was chosen as well.
            rig.controller.play_next(&set(&[ids[4], ids[1], ids[0]]));
            let heard = rig.listen(10);
            assert_eq!(heard[..3], ["b", "a", "e"], "{shuffle}");
            assert_eq!(heard.len(), 5);
        }
    }

    #[test]
    fn a_removed_track_plays_on() {
        let mut rig = rig(None);
        let ids = rig.controller.add(pieces(&["a", "b", "c"]), None);
        rig.controller.play(ids[1]);
        rig.sync();
        rig.controller.remove(&set(&[ids[1]]));
        assert_eq!(rig.controller.playing().unwrap().title, "b");
        assert_eq!(rig.listen(10), ["b", "c"]);
    }

    #[test]
    fn missing_files_are_skipped() {
        let mut rig = rig(None);
        rig.controller.set_repeat(Repeat::All);
        let items = vec![
            missing("x"),
            piece("a"),
            missing("y"),
            missing("z"),
            piece("b"),
        ];
        let ids = rig.controller.add(items, None);
        rig.controller.play(ids[0]);
        assert_eq!(rig.listen(4), ["a", "b", "a", "b"]);
        assert_eq!(rig.controller.take_messages().len(), 3);
    }

    #[test]
    fn a_list_of_missing_files_ends() {
        let mut rig = rig(None);
        rig.controller.set_repeat(Repeat::All);
        let ids = rig.controller.add(vec![missing("x"), missing("y")], None);
        rig.controller.play(ids[0]);
        assert_eq!(rig.listen(10), [""; 0]);
        assert_eq!(rig.controller.status().state, PlayState::Stopped);
        assert_eq!(rig.controller.take_messages().len(), 2);
    }

    #[test]
    fn repeat_one_and_the_next_button() {
        let mut rig = rig(None);
        let ids = rig.controller.add(pieces(&["a", "b"]), None);
        rig.controller.set_repeat(Repeat::One);
        rig.controller.play(ids[0]);
        for _ in 0..200 {
            rig.sync();
            pull(&rig.output);
        }
        assert_eq!(rig.controller.status().track, Some(ids[0]));
        rig.controller.next();
        rig.sync();
        assert_eq!(rig.controller.status().track, Some(ids[1]));
    }

    #[test]
    fn the_last_session_comes_back_paused() {
        let dir = Dir::new("session");
        {
            let mut rig = rig(dir.store());
            let ids = rig.controller.add(pieces(&["a", "b", "c"]), None);
            rig.controller.set_volume(0.3);
            rig.controller.set_skip_duplicates(false);
            rig.controller.set_enqueue(true);
            rig.controller.set_repeat(Repeat::All);
            rig.controller.play(ids[1]);
            rig.controller.seek(Duration::from_millis(100));
            rig.sync();
            rig.controller.toggle();
            rig.sync();
        }
        // Leaving again at once must not lose the place.
        drop(rig(dir.store()));
        let mut rig = rig(dir.store());
        rig.sync();
        let status = rig.controller.status();
        assert_eq!(
            (status.state, status.position),
            (PlayState::Paused, Duration::from_millis(100))
        );
        assert_eq!(rig.controller.playing().unwrap().title, "b");
        assert_eq!(rig.controller.volume(), 0.3);
        assert!(!rig.controller.skip_duplicates());
        assert!(rig.controller.enqueue());
        rig.controller.toggle();
        assert_eq!(rig.listen(3), ["b", "c", "a"]);
    }

    #[test]
    fn nothing_starts_by_itself_when_the_last_track_is_gone() {
        let dir = Dir::new("gone");
        let store = dir.store().unwrap();
        store.save_playlist(&[missing("x"), piece("a")]).unwrap();
        store
            .save_state(&State {
                current: Some(0),
                ..Default::default()
            })
            .unwrap();
        let mut rig = rig(Some(store));
        rig.sync();
        assert_eq!(rig.controller.status().state, PlayState::Stopped);
        assert_eq!(rig.controller.take_messages().len(), 1);
        rig.controller.next();
        assert_eq!(rig.listen(10), ["a"]);
    }

    /// Lets the player try, and the threads look, until nothing plays any more.
    fn settle(rig: &mut Rig) {
        for _ in 0..200 {
            rig.sync();
            pull(&rig.output);
        }
    }

    #[test]
    fn a_drive_that_is_gone_and_comes_back() {
        for shuffle in [false, true] {
            let dir = Dir::new(&format!("drive-{shuffle}"));
            std::fs::create_dir_all(&dir.0).unwrap();
            let away = |i: usize| Item {
                path: dir.0.join(format!("{i}.flac")),
                ..piece(&i.to_string())
            };
            let mut rig = rig(None);
            let ids = rig.controller.add((0..60).map(away).collect(), None);
            rig.controller.set_shuffle(shuffle);
            rig.controller.play(ids[0]);
            settle(&mut rig);
            assert_eq!(rig.controller.status().state, PlayState::Stopped);
            // Not one for every track.
            let messages = rig.controller.take_messages();
            assert_eq!(messages.len(), GIVE_UP_AFTER + 1);
            assert!(messages[GIVE_UP_AFTER].contains("connected?"));
            assert_eq!(rig.controller.playlist().current(), Some(ids[0]));

            for i in 0..60 {
                std::fs::copy(fixture("full.flac"), dir.0.join(format!("{i}.flac"))).unwrap();
            }
            rig.controller.toggle();
            let start = Instant::now();
            while rig.controller.playlist().items().iter().any(|i| i.failed) {
                assert!(start.elapsed() < Duration::from_secs(10));
                rig.sync();
            }
            assert_eq!(rig.controller.playing().unwrap().title, "0");
            assert_eq!(rig.listen(100).len(), 60, "{shuffle}");
        }
    }

    #[test]
    fn a_short_list_can_be_tried_again_with_next() {
        let dir = Dir::new("again");
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("a.flac");
        let mut rig = rig(None);
        let item = Item {
            path: path.clone(),
            ..piece("a")
        };
        let ids = rig.controller.add(vec![item, missing("x")], None);
        rig.controller.play(ids[0]);
        settle(&mut rig);
        assert_eq!(rig.controller.playlist().current(), Some(ids[0]));
        std::fs::copy(fixture("full.flac"), path).unwrap();
        rig.controller.next();
        assert_eq!(rig.listen(10), ["a"]);
    }

    #[test]
    fn a_deleted_album_does_not_end_the_music_for_good() {
        let mut rig = rig(None);
        let mut items = vec![piece("a")];
        items.extend((0..GIVE_UP_AFTER + 5).map(|_| missing("x")));
        items.push(piece("b"));
        let ids = rig.controller.add(items, None);
        rig.controller.play(ids[0]);
        assert_eq!(rig.listen(10), ["a"]);
        // What was heard last is still the current one.
        assert_eq!(rig.controller.playlist().current(), Some(ids[0]));
        rig.controller.next();
        // The other missing ones are skipped first.
        rig.sync();
        rig.sync();
        assert_eq!(rig.listen(10), ["b"]);
    }

    #[test]
    fn the_place_is_kept_until_the_file_is_back() {
        let dir = Dir::new("place");
        let store = dir.store().unwrap();
        let path = dir.0.join("a.flac");
        let item = Item {
            path: path.clone(),
            end: None,
            ..piece("a")
        };
        let at = Duration::from_secs(1);
        store.save_playlist(&[item, piece("b")]).unwrap();
        let state = State {
            current: Some(0),
            position: at,
            ..Default::default()
        };
        store.save_state(&state).unwrap();
        {
            let mut rig = rig(Some(store.clone()));
            rig.sync();
            // Trying in vain changes nothing either.
            rig.controller.toggle();
            rig.sync();
            assert_eq!(rig.controller.status().state, PlayState::Stopped);
            assert_eq!(rig.controller.take_messages().len(), 2);
        }
        assert_eq!(store.load_state(&mut Vec::new()).position, at);

        let mut rig = rig(Some(store));
        rig.sync();
        std::fs::copy(fixture("full.flac"), path).unwrap();
        rig.controller.toggle();
        rig.sync();
        let status = rig.controller.status();
        assert_eq!((status.state, status.position), (PlayState::Playing, at));
        assert_eq!(rig.listen(10), ["a", "b"]);
    }

    fn set_mode(path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn what_could_not_be_saved_is_tried_again() {
        let dir = Dir::new("full");
        std::fs::create_dir_all(&dir.0).unwrap();
        {
            let mut rig = rig(dir.store());
            set_mode(&dir.0, 0o555);
            rig.controller.add(pieces(&["a", "b"]), None);
            for _ in 0..3 {
                rig.controller.save();
                rig.sync();
            }
            set_mode(&dir.0, 0o755);
            assert_eq!(rig.controller.take_messages().len(), 1);
        }
        let mut problems = Vec::new();
        let saved = dir.store().unwrap().load_playlist(&mut problems);
        assert_eq!((saved.len(), problems.len()), (2, 0));
    }

    #[test]
    fn a_playlist_that_cannot_be_read_is_told_and_kept() {
        let dir = Dir::new("unreadable");
        std::fs::create_dir_all(&dir.0).unwrap();
        let list = dir.0.join("playlist.json");
        for text in ["[one", "[two"] {
            std::fs::write(&list, text).unwrap();
            let mut rig = rig(dir.store());
            let messages = rig.controller.take_messages();
            assert_eq!(messages.len(), 1);
            assert!(messages[0].contains("playlist.json.broken"), "{messages:?}");
        }
        std::fs::write(&list, "[three").unwrap();
        set_mode(&list, 0);
        {
            let mut rig = rig(dir.store());
            assert_eq!(rig.controller.take_messages().len(), 1);
            rig.controller.add(pieces(&["a"]), None);
        }
        let third = dir.0.join("playlist.json.broken.3");
        set_mode(&third, 0o600);
        assert_eq!(std::fs::read(third).unwrap(), b"[three");
        let read = |name: &str| std::fs::read(dir.0.join(name)).unwrap();
        assert_eq!(read("playlist.json.broken"), b"[one");
        assert_eq!(read("playlist.json.broken.2"), b"[two");
    }
}

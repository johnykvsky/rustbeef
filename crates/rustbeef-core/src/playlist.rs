//! The playlist, and what plays after what.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ReplayGain;
use crate::decode::AudioInfo;
use crate::player::Track;
use crate::text::natural_cmp;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// Given by the playlist. Never used twice while the program runs.
    #[serde(skip)]
    pub id: u64,
    #[serde(with = "crate::store::path")]
    pub path: PathBuf,
    /// The cue sheet it comes from, or the audio file if that has the sheet inside.
    #[serde(with = "crate::store::optional_path")]
    pub cue: Option<PathBuf>,
    /// In CD frames, see [`Track`].
    pub start: u64,
    pub end: Option<u64>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub year: Option<u32>,
    pub duration: Option<Duration>,
    pub info: AudioInfo,
    /// Only what a cue sheet says. The tags of the file are read when it is played.
    pub replay_gain: ReplayGain,
    /// It could not be played, so it is skipped until someone asks for it.
    #[serde(skip)]
    pub failed: bool,
}

impl Item {
    pub fn to_track(&self) -> Track {
        Track {
            id: self.id,
            path: self.path.clone(),
            start: self.start,
            end: self.end,
            replay_gain: self.replay_gain,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Title,
    Artist,
    Album,
    Track,
    Year,
    Length,
    Format,
    Path,
}

impl Column {
    fn compare(self, a: &Item, b: &Item) -> Ordering {
        let on_disc = |a: &Item, b: &Item| (a.disc, a.track).cmp(&(b.disc, b.track));
        let album = |a: &Item, b: &Item| natural_cmp(&a.album, &b.album).then(on_disc(a, b));
        match self {
            Self::Title => natural_cmp(&a.title, &b.title),
            Self::Artist => natural_cmp(&a.artist, &b.artist).then_with(|| album(a, b)),
            Self::Album => album(a, b),
            Self::Track => on_disc(a, b),
            Self::Year => a.year.cmp(&b.year).then_with(|| album(a, b)),
            Self::Length => a.duration.cmp(&b.duration),
            Self::Format => a.info.codec.cmp(&b.info.codec),
            Self::Path => natural_cmp(&a.path.to_string_lossy(), &b.path.to_string_lossy())
                .then(a.start.cmp(&b.start)),
        }
    }
}

/// Where playback goes on after the current track was removed: before these positions.
#[derive(Clone, Copy, Debug)]
struct Gap {
    item: usize,
    order: usize,
}

#[derive(Debug, Default)]
pub struct Playlist {
    /// Counts the changes of the list itself.
    revision: u64,
    items: Vec<Item>,
    last_id: u64,
    current: Option<u64>,
    gap: Option<Gap>,
    repeat: Repeat,
    shuffle: bool,
    /// All ids in the order they play in. Only with shuffle.
    order: Vec<u64>,
    /// The order after that one, once it is known.
    next_order: Option<Vec<u64>>,
}

impl Playlist {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Another number whenever items were added, removed or moved.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn get(&self, id: u64) -> Option<&Item> {
        self.items.iter().find(|item| item.id == id)
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.items.iter().position(|item| item.id == id)
    }

    pub fn current(&self) -> Option<u64> {
        self.current
    }

    pub fn total_duration(&self) -> Duration {
        self.items.iter().filter_map(|item| item.duration).sum()
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    /// The current track goes on, and everything else follows it in a new order.
    pub fn set_shuffle(&mut self, shuffle: bool) {
        self.shuffle = shuffle;
        self.next_order = None;
        self.order.clear();
        if shuffle {
            self.order = self.shuffled(None);
            if let Some(at) = self.current.and_then(|id| self.order_index(id)) {
                self.order.swap(0, at);
            }
        }
        if let Some(gap) = &mut self.gap {
            gap.order = 0;
        }
    }

    fn order_index(&self, id: u64) -> Option<usize> {
        self.order.iter().position(|&other| other == id)
    }

    /// `not_first` keeps a track from playing twice in a row.
    fn shuffled(&self, not_first: Option<u64>) -> Vec<u64> {
        let mut order: Vec<u64> = self.items.iter().map(|item| item.id).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, random(i + 1));
        }
        if order.len() > 1 && order.first().copied() == not_first {
            let other = 1 + random(order.len() - 1);
            order.swap(0, other);
        }
        order
    }

    /// Inserts before `at`, or at the end. Returns the new ids.
    pub fn insert(&mut self, mut new: Vec<Item>, at: Option<usize>) -> Vec<u64> {
        self.revision += 1;
        let at = at.unwrap_or(self.items.len()).min(self.items.len());
        for item in &mut new {
            self.last_id += 1;
            item.id = self.last_id;
        }
        let ids: Vec<u64> = new.iter().map(|item| item.id).collect();
        if let Some(gap) = &mut self.gap
            && at < gap.item
        {
            gap.item += new.len();
        }
        self.items.splice(at..at, new);
        if self.shuffle {
            self.next_order = None;
            // Somewhere in what is still to come.
            let first = match (self.current.and_then(|id| self.order_index(id)), self.gap) {
                (Some(current), _) => current + 1,
                (None, Some(gap)) => gap.order.min(self.order.len()),
                (None, None) => 0,
            };
            for &id in &ids {
                let place = first + random(self.order.len() - first + 1);
                self.order.insert(place, id);
            }
        }
        ids
    }

    pub fn remove(&mut self, ids: &HashSet<u64>) {
        self.revision += 1;
        let gap = match (self.current, self.gap) {
            (Some(current), _) if ids.contains(&current) => {
                let item = self.index_of(current).unwrap_or(0);
                Some(Gap {
                    item,
                    order: self.order_index(current).unwrap_or(0),
                })
            }
            (_, gap) => gap,
        };
        if let Some(gap) = gap {
            // Count what stays before it.
            let items = self
                .items
                .iter()
                .take(gap.item)
                .filter(|i| !ids.contains(&i.id))
                .count();
            let order = self
                .order
                .iter()
                .take(gap.order)
                .filter(|id| !ids.contains(id))
                .count();
            self.gap = Some(Gap { item: items, order });
            if self.current.is_some_and(|id| ids.contains(&id)) {
                self.current = None;
            }
        }
        self.items.retain(|item| !ids.contains(&item.id));
        self.order.retain(|id| !ids.contains(id));
        self.next_order = None;
    }

    pub fn clear(&mut self) {
        self.revision += 1;
        self.items.clear();
        self.order.clear();
        self.next_order = None;
        self.current = None;
        self.gap = None;
    }

    /// Moves items, which keep their order, to before the item that is at `to` now.
    pub fn move_to(&mut self, ids: &HashSet<u64>, to: usize) {
        let to = to.min(self.items.len());
        let old: Vec<u64> = self.items.iter().map(|item| item.id).collect();
        // Those before the target, then the moved ones, then the rest.
        let place = |i: usize, id: u64| match (ids.contains(&id), i < to) {
            (true, _) => 1,
            (false, true) => 0,
            (false, false) => 2,
        };
        let places: HashMap<u64, u8> = old
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, place(i, id)))
            .collect();
        self.items.sort_by_key(|item| places[&item.id]);
        if self.items.iter().map(|item| item.id).ne(old) {
            self.revision += 1;
        }
    }

    /// Puts these behind the current track, which itself stays where it is.
    pub fn play_next(&mut self, ids: &HashSet<u64>) {
        let mut ids = ids.clone();
        if let Some(current) = self.current {
            ids.remove(&current);
        }
        for item in self.items.iter_mut().filter(|item| ids.contains(&item.id)) {
            item.failed = false;
        }
        let to = self.position(1);
        if !self.shuffle {
            return self.move_to(&ids, to);
        }
        // Only the order changes, not the list.
        let to = to.min(self.order.len());
        let (before, after) = self.order.split_at(to);
        let rest = |part: &[u64]| -> Vec<u64> {
            let stay = part.iter().filter(|id| !ids.contains(id));
            stay.copied().collect()
        };
        let before = rest(before);
        let chosen = self.items.iter().map(|item| item.id);
        let chosen: Vec<u64> = chosen.filter(|id| ids.contains(id)).collect();
        if let Some(gap) = &mut self.gap {
            gap.order = before.len();
        }
        self.order = [before, chosen, rest(after)].concat();
        self.next_order = None;
    }

    pub fn sort(&mut self, column: Column, descending: bool) {
        self.revision += 1;
        self.items.sort_by(|a, b| {
            let order = column.compare(a, b);
            if descending { order.reverse() } else { order }
        });
    }

    /// Indexes of the items that contain every word, in any of their texts.
    pub fn find(&self, query: &str) -> Vec<usize> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let matches = |item: &Item| {
            let name = item.path.file_name().unwrap_or_default().to_string_lossy();
            let text = [
                &item.title,
                &item.artist,
                &item.album,
                &item.album_artist,
                &*name,
            ];
            let text = text.map(str::to_lowercase);
            words
                .iter()
                .all(|word| text.iter().any(|t| t.contains(word)))
        };
        (0..self.items.len())
            .filter(|&i| matches(&self.items[i]))
            .collect()
    }

    pub fn set_failed(&mut self, id: u64, failed: bool) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.failed = failed;
        }
    }

    /// This track is playing now, either because it was next or because someone chose it.
    pub fn set_current(&mut self, id: u64) {
        if self.index_of(id).is_none() {
            return;
        }
        if self.shuffle && self.current != Some(id) {
            self.advance_order(id);
        }
        self.current = Some(id);
        self.gap = None;
    }

    fn advance_order(&mut self, id: u64) {
        let here = self.current.and_then(|current| self.order_index(current));
        // Into the next round?
        let rest = &self.order[here.map_or(0, |here| here + 1)..];
        if !rest.iter().any(|&id| self.is_playable(id)) && self.first_of_next_order() == Some(id) {
            self.order = self.next_order.take().unwrap_or_default();
            return;
        }
        let Some(from) = self.order_index(id) else {
            return;
        };
        let next = match (here, self.gap) {
            (Some(here), _) => here + 1,
            (None, Some(gap)) => gap.order,
            (None, None) => 0,
        };
        // Someone chose a track from later on: play it now, and leave the others in line.
        if from > next {
            self.order.remove(from);
            self.order.insert(next, id);
        }
    }

    /// What plays when the current track is over. The answer stays the same until something
    /// changes.
    pub fn next_after_end(&mut self) -> Option<u64> {
        if self.repeat == Repeat::One
            && let Some(id) = self.current
            && self.is_playable(id)
        {
            return Some(id);
        }
        self.next_track()
    }

    /// What the "next" button plays.
    pub fn next_track(&mut self) -> Option<u64> {
        let start = self.position(1);
        let line = self.line();
        let wanted = |id: &u64| self.is_playable(*id);
        if let Some(id) = line.iter().skip(start).find(|id| wanted(id)) {
            return Some(*id);
        }
        if self.repeat == Repeat::Off {
            return None;
        }
        if !self.shuffle {
            return line.into_iter().find(wanted);
        }
        if self.next_order.is_none() {
            let mut order = self.shuffled(self.current);
            // What fails is skipped, so it must not come first.
            let good = |id: &u64| self.is_playable(*id) && Some(*id) != self.current;
            if let Some(first) = order.iter().position(good) {
                order.swap(0, first);
            }
            self.next_order = Some(order);
        }
        self.first_of_next_order()
    }

    fn first_of_next_order(&self) -> Option<u64> {
        self.next_order
            .as_ref()?
            .iter()
            .copied()
            .find(|&id| self.is_playable(id))
    }

    fn is_playable(&self, id: u64) -> bool {
        self.get(id).is_some_and(|item| !item.failed)
    }

    /// What the "previous" button plays.
    pub fn previous(&self) -> Option<u64> {
        let line = self.line();
        let wanted = |id: &&u64| self.is_playable(**id);
        let start = self.position(0).min(line.len());
        let before = line[..start].iter().rev().find(wanted);
        if before.is_none() && self.repeat != Repeat::Off && !self.shuffle {
            return line.iter().rev().find(wanted).copied();
        }
        before.copied()
    }

    /// The ids in the order they play in.
    fn line(&self) -> Vec<u64> {
        if self.shuffle {
            self.order.clone()
        } else {
            self.items.iter().map(|item| item.id).collect()
        }
    }

    /// The place of the current track in that line, or `after` places behind it.
    fn position(&self, after: usize) -> usize {
        let index = match self.current {
            Some(id) if self.shuffle => self.order_index(id),
            Some(id) => self.index_of(id),
            None => None,
        };
        match (index, self.gap) {
            (Some(index), _) => index + after,
            (None, Some(gap)) => {
                if self.shuffle {
                    gap.order
                } else {
                    gap.item
                }
            }
            (None, None) => 0,
        }
    }
}

/// Below `limit`. Good enough for music, and saves a dependency.
fn random(limit: usize) -> usize {
    (RandomState::new().build_hasher().finish() % limit.max(1) as u64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(titles: &[&str]) -> Playlist {
        let mut list = Playlist::default();
        list.insert(titles.iter().map(|t| item(t)).collect(), None);
        list
    }

    fn item(title: &str) -> Item {
        Item {
            title: title.into(),
            ..Default::default()
        }
    }

    fn titles(list: &Playlist) -> String {
        list.items().iter().map(|i| i.title.as_str()).collect()
    }

    fn ids(ids: &[u64]) -> HashSet<u64> {
        ids.iter().copied().collect()
    }

    /// Plays to the end, or `limit` tracks.
    fn play(list: &mut Playlist, limit: usize) -> Vec<u64> {
        let mut played = Vec::new();
        while played.len() < limit
            && let Some(id) = list.next_after_end()
        {
            assert_eq!(list.next_after_end(), Some(id), "changed its mind");
            list.set_current(id);
            played.push(id);
        }
        played
    }

    #[test]
    fn plays_in_order_and_repeats() {
        let mut list = list(&["a", "b", "c"]);
        assert_eq!(play(&mut list, 10), [1, 2, 3]);
        list.set_repeat(Repeat::All);
        assert_eq!(play(&mut list, 4), [1, 2, 3, 1]);
        list.set_repeat(Repeat::One);
        assert_eq!(play(&mut list, 3), [1, 1, 1]);
        assert_eq!(list.next_track(), Some(2));
        assert_eq!(list.previous(), Some(3));
        list.set_repeat(Repeat::Off);
        assert_eq!(list.previous(), None);
    }

    #[test]
    fn shuffle_plays_everything_once_per_round() {
        let mut list = list(&["a", "b", "c", "d", "e", "f"]);
        list.set_current(4);
        list.set_shuffle(true);
        let mut round = play(&mut list, 100);
        assert_eq!(round.len(), 5);
        round.push(4);
        round.sort_unstable();
        assert_eq!(round, [1, 2, 3, 4, 5, 6]);

        list.set_repeat(Repeat::All);
        let rounds = play(&mut list, 60);
        for round in rounds.chunks(6) {
            assert_eq!(ids(round).len(), 6, "{rounds:?}");
        }
        assert!(rounds.windows(2).all(|w| w[0] != w[1]));
    }

    #[test]
    fn previous_goes_back_through_a_shuffle() {
        let mut list = list(&["a", "b", "c", "d", "e"]);
        list.set_shuffle(true);
        let played = play(&mut list, 3);
        // Someone picks a track: the way back is still what was heard.
        let chosen = (1..=5).find(|id| !played.contains(id)).unwrap();
        list.set_current(chosen);
        for &id in played.iter().rev() {
            assert_eq!(list.previous(), Some(id));
            list.set_current(id);
        }
        assert_eq!(list.previous(), None);
    }

    #[test]
    fn tracks_added_during_a_shuffle_are_played() {
        let mut list = list(&["a", "b"]);
        list.set_shuffle(true);
        let first = play(&mut list, 1);
        list.insert(vec![item("c"), item("d")], None);
        let rest = play(&mut list, 10);
        assert_eq!(rest.len(), 3);
        assert!(!rest.contains(&first[0]));
    }

    #[test]
    fn removing_the_current_track_goes_on_behind_it() {
        for shuffle in [false, true] {
            let mut list = list(&["a", "b", "c", "d", "e"]);
            list.set_shuffle(shuffle);
            let played = play(&mut list, 2);
            let next = list.next_track().unwrap();
            list.remove(&ids(&[played[1]]));
            assert_eq!(list.current(), None);
            assert_eq!(list.next_track(), Some(next), "shuffle: {shuffle}");
            assert_eq!(list.previous(), Some(played[0]));
            // One that was played, and the one that would be next.
            list.remove(&ids(&[played[0], next]));
            assert_eq!(play(&mut list, 10).len(), 2);
        }
    }

    #[test]
    fn failed_tracks_are_skipped_and_end_it_when_nothing_is_left() {
        for shuffle in [false, true] {
            let mut list = list(&["a", "b", "c"]);
            list.set_repeat(Repeat::All);
            list.set_shuffle(shuffle);
            list.set_failed(2, true);
            assert!(!play(&mut list, 20).contains(&2));
            list.set_failed(1, true);
            list.set_failed(3, true);
            assert_eq!(list.next_after_end(), None);
            list.set_repeat(Repeat::One);
            assert_eq!(list.next_after_end(), None);
        }
    }

    #[test]
    fn moving() {
        let mut list = list(&["a", "b", "c", "d", "e"]);
        list.move_to(&ids(&[1, 3]), 4);
        assert_eq!(titles(&list), "bdace");
        list.move_to(&ids(&[5, 4]), 0);
        assert_eq!(titles(&list), "debac");
        list.move_to(&ids(&[4]), 1);
        assert_eq!(titles(&list), "debac");
        list.move_to(&ids(&[4]), 99);
        assert_eq!(titles(&list), "ebacd");
    }

    #[test]
    fn sorting_keeps_albums_together() {
        let mut list = Playlist::default();
        let entry = |title: &str, album: &str, disc, track| Item {
            title: title.into(),
            album: album.into(),
            disc,
            track: Some(track),
            ..Default::default()
        };
        list.insert(
            vec![
                entry("c", "Z", None, 1),
                entry("b", "a", Some(2), 1),
                entry("a", "A", Some(1), 10),
                entry("d", "A", Some(1), 9),
            ],
            None,
        );
        list.sort(Column::Album, false);
        assert_eq!(titles(&list), "dabc");
        list.sort(Column::Title, true);
        assert_eq!(titles(&list), "dcba");
    }

    #[test]
    fn finding() {
        let mut list = Playlist::default();
        let item = Item {
            title: "Żółty".into(),
            artist: "The Band".into(),
            path: "/x/File7.mp3".into(),
            ..Default::default()
        };
        list.insert(vec![item, Item::default()], None);
        for query in ["żół", "BAND żółty", "file7", " band  "] {
            assert_eq!(list.find(query), [0], "{query}");
        }
        assert_eq!(list.find("band blue"), [0; 0]);
        assert_eq!(list.find(""), [0, 1]);
    }

    #[test]
    fn an_empty_list_has_nothing_to_play() {
        let mut list = Playlist::default();
        list.set_repeat(Repeat::All);
        list.set_shuffle(true);
        assert_eq!((list.next_track(), list.previous()), (None, None));
        list.set_current(5);
        assert_eq!(list.current(), None);
    }
}

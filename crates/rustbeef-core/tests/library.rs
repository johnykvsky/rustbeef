//! Scanning real files: tags, cue sheets, folders, M3U lists and the saved session.

use std::fs;
use std::ops::Deref;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustbeef_core::store::State;
use rustbeef_core::{Item, Repeat, Scan, Store, m3u, scan};

const LENGTH: Duration = Duration::from_secs(3);

/// A folder that is deleted at the end of the test.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rustbeef-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// Copies a fixture into the folder.
    fn add(&self, fixture: &str, name: impl AsRef<Path>) -> PathBuf {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        let to = self.0.join(name);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(from, &to).unwrap();
        to
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

impl Deref for Dir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scan_one(path: &Path) -> Scan {
    scan(&[path.to_owned()])
}

fn good(path: &Path) -> Vec<Item> {
    let scan = scan_one(path);
    assert!(scan.problems.is_empty(), "{:?}", scan.problems);
    scan.items
}

fn titles(items: &[Item]) -> Vec<&str> {
    items.iter().map(|item| item.title.as_str()).collect()
}

const CUE: &str = "PERFORMER \"The Band\"\nTITLE \"The Album\"\nREM DATE 1998\nFILE \"Album.wav\" WAVE\n\
    TRACK 01 AUDIO\nTITLE \"One\"\nINDEX 01 00:00:00\n\
    TRACK 02 AUDIO\nTITLE \"Two\"\nPERFORMER \"Guest\"\nINDEX 00 00:00:70\nINDEX 01 00:01:00\n\
    TRACK 03 AUDIO\nTITLE \"Three\"\nINDEX 01 00:02:30\n";

#[test]
fn tags_of_every_format() {
    for name in [
        "tagged.flac",
        "tagged.mp3",
        "tagged.ogg",
        "tagged.wav",
        "tagged.m4a",
        "tagged.aiff",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let items = good(&path);
        let item = &items[0];
        assert_eq!(
            (
                item.title.as_str(),
                item.artist.as_str(),
                item.album.as_str(),
                item.genre.as_str()
            ),
            ("Zażółć gęślą", "Jan Óskar", "Płyta", "Jazz"),
            "{name}"
        );
        assert_eq!((item.track, item.year), (Some(3), Some(1998)), "{name}");
        if !name.ends_with("wav") {
            assert_eq!(
                (item.album_artist.as_str(), item.disc),
                ("Różni", Some(2)),
                "{name}"
            );
        }
    }
}

#[test]
fn an_old_mp3_tag_in_a_local_encoding() {
    let dir = Dir::new("id3v1");
    let path = dir.add("a.mp3", "old.mp3");
    let mut tag = vec![0; 128];
    let mut put = |at: usize, text: &[u8]| tag[at..at + text.len()].copy_from_slice(text);
    put(0, b"TAG");
    // UTF-8 where only Latin-1 is allowed, as many programs do.
    put(3, "Żółw".as_bytes());
    put(33, b"Somebody");
    put(93, b"1987");
    let mut data = fs::read(&path).unwrap();
    data.extend(tag);
    fs::write(&path, data).unwrap();
    let item = &good(&path)[0];
    assert_eq!(
        (item.title.as_str(), item.artist.as_str()),
        ("Żółw", "Somebody")
    );
    assert_eq!(item.year, Some(1987));
}

#[test]
fn without_tags_the_file_name_is_the_title() {
    let dir = Dir::new("plain");
    let item = &good(&dir.add("full.wav", "01 - Some song.wav"))[0];
    assert_eq!(
        (item.title.as_str(), item.artist.as_str()),
        ("01 - Some song", "")
    );
    assert_eq!(item.duration, Some(LENGTH));
    assert_eq!(item.info.codec, "PCM");
}

#[test]
fn a_folder_with_a_cue_sheet_shows_its_tracks_only() {
    let dir = Dir::new("cue");
    // The sheet still names the WAV that was compressed since.
    let audio = dir.add("full.flac", "Album.flac");
    let cue = dir.write("Album.cue", CUE);
    dir.add("a.mp3", "Bonus.mp3");
    dir.write("cover.jpg", "not a picture");
    let items = good(&dir);
    assert_eq!(titles(&items), ["One", "Two", "Three", "Bonus"]);
    let two = &items[1];
    assert_eq!((two.start, two.end), (75, Some(180)));
    assert_eq!(two.duration, Some(Duration::from_millis(1400)));
    assert_eq!(
        (two.artist.as_str(), two.album_artist.as_str()),
        ("Guest", "The Band")
    );
    assert_eq!(
        (two.album.as_str(), two.year, two.track),
        ("The Album", Some(1998), Some(2))
    );
    assert_eq!((&two.path, two.cue.as_ref()), (&audio, Some(&cue)));
    let three = &items[2];
    assert_eq!(
        (three.end, three.duration),
        (None, Some(Duration::from_millis(600)))
    );

    // The same if only the sheet is given, or both files.
    assert_eq!(good(&cue).len(), 3);
    assert_eq!(scan(&[audio, cue]).items.len(), 3);
}

#[test]
fn two_cue_sheets_for_the_same_file_count_once() {
    let dir = Dir::new("twice");
    dir.add("full.flac", "Album.flac");
    dir.write("Album.cue", CUE);
    dir.write("Album.flac.cue", CUE.replace("Album.wav", "Album.flac"));
    assert_eq!(good(&dir).len(), 3);
}

#[test]
fn a_cue_sheet_with_one_file_per_track() {
    let dir = Dir::new("split");
    dir.add("tagged.flac", "01.flac");
    dir.add("b.flac", "02.flac");
    dir.write(
        "disc.cue",
        "TITLE \"The Album\"\nFILE \"01.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"One\"\nINDEX 01 00:00:00\n\
         TRACK 02 AUDIO\nTITLE \"Two\"\nINDEX 00 00:01:00\nFILE \"02.wav\" WAVE\nINDEX 01 00:00:00\n",
    );
    let items = good(&dir);
    // The first file has a tag of its own.
    assert_eq!(titles(&items), ["Zażółć gęślą", "Two"]);
    assert!(
        items
            .iter()
            .all(|i| i.start == 0 && i.end.is_none() && i.album == "The Album")
    );
}

#[test]
fn a_cue_sheet_inside_a_flac() {
    let dir = Dir::new("embedded");
    let audio = dir.add("embedded.flac", "x.flac");
    let items = good(&dir);
    assert_eq!(titles(&items), ["First", "Second"]);
    assert_eq!((items[0].end, items[1].start), (Some(100), 100));
    assert_eq!(items[0].cue.as_ref(), Some(&audio));
}

#[test]
fn problems_are_told_and_do_not_stop_the_rest() {
    let dir = Dir::new("problems");
    dir.add("a.flac", "1.flac");
    dir.write("2.mp3", "this is not music");
    dir.write("3.cue", CUE);
    dir.write("4.wav", "");
    let scan = scan_one(&dir);
    assert_eq!(titles(&scan.items), ["1"]);
    let mut names: Vec<_> = scan
        .problems
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["2.mp3", "3.cue", "4.wav"]);
    assert_eq!(scan_one(Path::new("/does/not/exist.mp3")).problems.len(), 1);
}

#[test]
fn folders_in_natural_order_and_links_in_circles() {
    let dir = Dir::new("order");
    for name in [
        "CD10/1.wav",
        "CD2/10.wav",
        "CD2/9.wav",
        "z.wav",
        ".hidden/x.wav",
        "CD2/.y.wav",
    ] {
        dir.add("full.wav", name);
    }
    std::os::unix::fs::symlink(&*dir, dir.join("CD2/back")).unwrap();
    assert_eq!(titles(&good(&dir)), ["z", "9", "10", "1"]);
}

#[test]
fn m3u_there_and_back() {
    let dir = Dir::new("m3u");
    dir.add("full.flac", "music/Album.flac");
    fs::write(dir.join("music/Album.cue"), CUE).unwrap();
    dir.add("a.flac", "music/#1 żółć.flac");
    let outside = Dir::new("m3u-outside");
    outside.add("b.flac", "b.flac");
    let mut items = good(&dir);
    items.extend(good(&outside));
    let list = dir.join("list.m3u8");
    m3u::write(&list, &items).unwrap();

    let text = fs::read_to_string(&list).unwrap();
    assert!(text.contains("\nmusic/Album.cue\n"), "{text}");
    assert_eq!(text.matches("Album.cue").count(), 1);
    assert!(
        text.contains(&format!("\n{}\n", outside.join("b.flac").display())),
        "{text}"
    );
    assert_eq!(good(&list), items);

    // The list and its music moved to another place.
    let moved = dir.join("moved");
    fs::create_dir(&moved).unwrap();
    fs::rename(dir.join("music"), moved.join("music")).unwrap();
    fs::rename(&list, moved.join("list.m3u8")).unwrap();
    assert_eq!(titles(&good(&moved.join("list.m3u8"))), titles(&items));
}

#[test]
fn m3u_from_other_programs() {
    let dir = Dir::new("m3u-other");
    let file = dir.add("a.flac", "sub/żółw.flac");
    let url = format!("file://{}", file.to_str().unwrap().replace('ż', "%C5%BC"));
    let mut list = format!("\u{feff}#EXTM3U\r\n#EXTINF:1,x\r\nsub\\żółw.flac\r\n\r\n{url}\r\n");
    list.push_str("http://radio.example/stream\r\nmissing.flac");
    let found = m3u::read(&dir.write("a.m3u", &list)).unwrap();
    assert_eq!(found, [file.clone(), file, dir.join("missing.flac")]);
}

#[test]
fn names_that_are_not_text() {
    let dir = Dir::new("bytes");
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.wav");
    let path = dir.add("full.wav", name);
    let items = good(&dir);
    assert_eq!(items[0].path, path);
    let list = dir.join("list.m3u");
    m3u::write(&list, &items).unwrap();
    assert_eq!(good(&list)[0].path, path);
    let store = Store::new(dir.join("state"));
    store.save_playlist(&items).unwrap();
    assert_eq!(store.load_playlist(&mut vec![]), items);
}

#[test]
fn the_session_is_restored() {
    let dir = Dir::new("store");
    let store = Store::new(dir.join("a/b"));
    assert_eq!(
        (
            store.load_state(&mut vec![]),
            store.load_playlist(&mut vec![])
        ),
        (State::default(), vec![])
    );
    dir.add("full.flac", "Album.flac");
    dir.write("Album.cue", CUE);
    let items = good(&dir);
    let state = State {
        device: Some("hw:CARD=DAC,DEV=0".into()),
        replay_gain: rustbeef_core::ReplayGainMode::Album,
        current: Some(2),
        position: Duration::from_millis(1234),
        volume: 0.5,
        loud: 0.5,
        volumes: [("hw:CARD=DAC,DEV=0".into(), 0.4)].into(),
        repeat: Repeat::All,
        shuffle: true,
        skip_duplicates: false,
        enqueue: true,
        tray: false,
    };
    store.save_playlist(&items).unwrap();
    store.save_state(&state).unwrap();
    assert_eq!(
        (
            store.load_state(&mut vec![]),
            store.load_playlist(&mut vec![])
        ),
        (state, items)
    );

    // A damaged file is kept aside instead of being overwritten.
    fs::write(dir.join("a/b/state.json"), "{oops").unwrap();
    assert_eq!(store.load_state(&mut vec![]), State::default());
    assert_eq!(
        fs::read(dir.join("a/b/state.json.broken")).unwrap(),
        b"{oops"
    );
}

#[test]
fn a_saved_list_keeps_its_permissions_and_read_only_ones_stay() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("mode");
    dir.add("full.flac", "a.flac");
    let items = good(&dir);
    let list = dir.write("list.m3u8", "old");
    let mode = |mode| fs::set_permissions(&list, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o600);
    m3u::write(&list, &items).unwrap();
    assert_eq!(
        fs::metadata(&list).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let before = fs::read(&list).unwrap();
    mode(0o444);
    assert!(m3u::write(&list, &[]).is_err());
    assert_eq!(fs::read(&list).unwrap(), before);
}

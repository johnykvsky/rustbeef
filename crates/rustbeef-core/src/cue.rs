//! Cue sheets: a text file that says which track is where in which audio file.

use std::path::{Path, PathBuf};

use crate::ReplayGain;
use crate::library::is_audio;
use crate::player::CD_FRAMES_PER_SECOND;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    pub title: Option<String>,
    pub performer: Option<String>,
    pub genre: Option<String>,
    pub date: Option<String>,
    pub disc: Option<u32>,
    pub replay_gain: ReplayGain,
    /// As written in the sheet.
    pub files: Vec<String>,
    pub tracks: Vec<CueTrack>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CueTrack {
    pub number: u32,
    pub title: Option<String>,
    pub performer: Option<String>,
    /// Index into `files`.
    pub file: usize,
    /// In CD frames.
    pub start: u64,
    /// Where the next track in the same file begins.
    pub end: Option<u64>,
    pub replay_gain: ReplayGain,
}

/// Never fails: lines that make no sense are skipped, and there may be no tracks.
pub fn parse(text: &str) -> Sheet {
    struct Open {
        track: CueTrack,
        audio: bool,
        placed: bool,
    }
    let mut sheet = Sheet::default();
    let mut tracks: Vec<Open> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let (command, rest) = split_word(line);
        let value = || Some(unquote(rest)).filter(|v| !v.is_empty());
        match command.to_ascii_uppercase().as_str() {
            "FILE" => {
                // The type (WAVE, MP3...) follows the name, which may lack its quotes.
                let name = match rest.strip_prefix('"').and_then(|r| r.rsplit_once('"')) {
                    Some((name, _)) => name,
                    None => rest
                        .rsplit_once(char::is_whitespace)
                        .map_or(rest, |(name, _)| name),
                };
                sheet.files.push(name.trim().to_owned());
            }
            "TRACK" => {
                let (number, kind) = split_word(rest);
                tracks.push(Open {
                    track: CueTrack {
                        number: number.parse().unwrap_or(0),
                        ..Default::default()
                    },
                    audio: kind.is_empty() || kind.eq_ignore_ascii_case("AUDIO"),
                    placed: false,
                });
            }
            "INDEX" => {
                let (number, time) = split_word(rest);
                // 00 is the pause before a track, and players leave it to the one before.
                // With EAC it can even be in the file before.
                if let (Ok(1..), Some(open), Some(start)) =
                    (number.parse::<u32>(), tracks.last_mut(), parse_time(time))
                    && !open.placed
                    && !sheet.files.is_empty()
                {
                    open.track.start = start;
                    open.track.file = sheet.files.len() - 1;
                    open.placed = true;
                }
            }
            "TITLE" => match tracks.last_mut() {
                Some(open) => open.track.title = value(),
                None => sheet.title = value(),
            },
            "PERFORMER" => match tracks.last_mut() {
                Some(open) => open.track.performer = value(),
                None => sheet.performer = value(),
            },
            "REM" => {
                let (key, rest) = split_word(rest);
                let gain = match tracks.last_mut() {
                    Some(open) => &mut open.track.replay_gain,
                    None => &mut sheet.replay_gain,
                };
                if gain.set(key, &unquote(rest)) || !tracks.is_empty() {
                    continue;
                }
                let value = Some(unquote(rest)).filter(|v| !v.is_empty());
                match key.to_ascii_uppercase().as_str() {
                    "GENRE" => sheet.genre = value,
                    "DATE" => sheet.date = value,
                    "DISCNUMBER" => sheet.disc = value.and_then(|v| v.parse().ok()),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    tracks.retain(|open| open.placed);
    for i in 1..tracks.len() {
        let (file, start) = (tracks[i].track.file, tracks[i].track.start);
        let before = &mut tracks[i - 1].track;
        if before.file == file {
            before.end = Some(start.max(before.start));
        }
    }
    // Data tracks of a mixed CD are only good to end the track before them.
    sheet.tracks = tracks
        .into_iter()
        .filter(|open| open.audio)
        .map(|open| open.track)
        .collect();
    sheet
}

fn split_word(s: &str) -> (&str, &str) {
    s.split_once(char::is_whitespace)
        .map_or((s, ""), |(word, rest)| (word, rest.trim()))
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix('"').unwrap_or(s);
    s.strip_suffix('"').unwrap_or(s).trim().to_owned()
}

/// "MM:SS:FF", with 75 frames per second.
fn parse_time(s: &str) -> Option<u64> {
    let mut parts = s.split(':').map(|part| part.trim().parse::<u64>().ok());
    let (minutes, seconds, frames) = (parts.next()??, parts.next()??, parts.next()??);
    let seconds = minutes.checked_mul(60)?.checked_add(seconds)?;
    seconds
        .checked_mul(CD_FRAMES_PER_SECOND)?
        .checked_add(frames)
}

/// Finds the audio files of a sheet. Often the names are not right any more, mostly because the
/// WAV was compressed later.
pub fn find_files(cue: &Path, sheet: &Sheet) -> Vec<Option<PathBuf>> {
    let dir = cue.parent().unwrap_or(Path::new(""));
    let mut names: Vec<PathBuf> = std::fs::read_dir(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    })
    .map(|entries| entries.flatten().map(|e| dir.join(e.file_name())).collect())
    .unwrap_or_default();
    names.retain(|path| is_audio(path));
    names.sort();
    sheet
        .files
        .iter()
        .map(|name| find_file(cue, dir, name, &names, sheet.files.len()))
        .collect()
}

fn find_file(
    cue: &Path,
    dir: &Path,
    name: &str,
    names: &[PathBuf],
    count: usize,
) -> Option<PathBuf> {
    let direct = dir.join(name);
    if is_audio(&direct) && direct.is_file() {
        return Some(direct);
    }
    let name = name.replace('\\', "/");
    let direct = dir.join(&name);
    if is_audio(&direct) && direct.is_file() {
        return Some(direct);
    }
    let lower = |path: &Path, stem: bool| {
        let part = if stem {
            path.file_stem()
        } else {
            path.file_name()
        };
        part.map(|p| p.to_string_lossy().to_lowercase())
    };
    let name = Path::new(&name);
    let find = |wanted: Option<String>, stem: bool| {
        wanted.and_then(|w| {
            names
                .iter()
                .find(|p| lower(p, stem).as_ref() == Some(&w))
                .cloned()
        })
    };
    find(lower(name, false), false)
        .or_else(|| find(lower(name, true), true))
        // "Album.cue" or "Album.flac.cue" next to "Album.flac".
        .or_else(|| {
            if count == 1 {
                find(lower(cue, true), true)
            } else {
                None
            }
        })
        .or_else(|| {
            if count == 1 {
                find(lower(cue, true), false)
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: u64, seconds: u64, frames: u64) -> u64 {
        (minutes * 60 + seconds) * 75 + frames
    }

    #[test]
    fn one_file_with_many_tracks() {
        let sheet = parse(
            "REM GENRE Jazz\r\nREM DATE 1998\r\nPERFORMER \"The Band\"\r\nTITLE \"A \"Quoted\" Album\"\r\n\
             FILE \"The Album.wav\" WAVE\r\n  TRACK 01 AUDIO\r\n    TITLE \"One\"\r\n    INDEX 01 00:00:00\r\n\
             \x20 TRACK 02 AUDIO\r\n    TITLE \"Two\"\r\n    PERFORMER \"Guest\"\r\n    INDEX 00 03:58:10\r\n    INDEX 01 04:00:12\r\n\
             \x20 TRACK 03 AUDIO\r\n    ISRC ABC123\r\n    INDEX 01 104:30:74\r\n",
        );
        assert_eq!(sheet.title.as_deref(), Some("A \"Quoted\" Album"));
        assert_eq!(sheet.performer.as_deref(), Some("The Band"));
        assert_eq!(
            (sheet.genre.as_deref(), sheet.date.as_deref()),
            (Some("Jazz"), Some("1998"))
        );
        assert_eq!(sheet.files, ["The Album.wav"]);
        let places: Vec<_> = sheet
            .tracks
            .iter()
            .map(|t| (t.number, t.start, t.end))
            .collect();
        assert_eq!(
            places,
            [
                (1, 0, Some(at(4, 0, 12))),
                (2, at(4, 0, 12), Some(at(104, 30, 74))),
                (3, at(104, 30, 74), None)
            ]
        );
        assert_eq!(sheet.tracks[1].performer.as_deref(), Some("Guest"));
        assert_eq!(sheet.tracks[2].title, None);
    }

    #[test]
    fn one_file_per_track_with_the_pause_in_the_file_before() {
        let sheet = parse(
            "FILE \"1.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nINDEX 00 03:00:00\n\
             FILE \"2.wav\" WAVE\nINDEX 01 00:00:00\nTRACK 03 AUDIO\nINDEX 00 02:00:00\nFILE 3 x.mp3 MP3\nINDEX 01 00:00:00",
        );
        assert_eq!(sheet.files, ["1.wav", "2.wav", "3 x.mp3"]);
        let places: Vec<_> = sheet
            .tracks
            .iter()
            .map(|t| (t.file, t.start, t.end))
            .collect();
        assert_eq!(places, [(0, 0, None), (1, 0, None), (2, 0, None)]);
    }

    #[test]
    fn a_data_track_ends_the_music() {
        let sheet = parse(
            "FILE \"cd.bin\" BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 02 MODE1/2352\nINDEX 01 05:00:00",
        );
        assert_eq!(sheet.tracks.len(), 1);
        assert_eq!(sheet.tracks[0].end, Some(at(5, 0, 0)));
    }

    #[test]
    fn nonsense_does_no_harm() {
        for text in [
            "",
            "FILE",
            "FILE \"",
            "TRACK",
            "INDEX 01",
            "INDEX 01 00:00:00",
            "TRACK 01 AUDIO\nINDEX 01 00:00:00",
            "FILE \"a\" WAVE\nTRACK xx AUDIO\nINDEX 01 aa:bb:cc",
            "FILE \"a\" WAVE\nTRACK 1 AUDIO\nINDEX 01 99999999999999999999:0:0",
            "FILE \"a\" WAVE\nTRACK 1 AUDIO\nINDEX 01 9999999999999999999:0:0",
            "\u{0}żółć\u{0}",
        ] {
            assert!(parse(text).tracks.is_empty(), "{text}");
        }
    }

    #[test]
    fn tracks_in_the_wrong_order_do_not_end_before_they_start() {
        let sheet = parse(
            "FILE \"a.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 05:00:00\nTRACK 02 AUDIO\nINDEX 01 01:00:00",
        );
        assert_eq!(sheet.tracks[0].end, Some(sheet.tracks[0].start));
    }

    #[test]
    fn replay_gain_of_the_album_and_the_tracks() {
        let sheet = parse(
            "REM REPLAYGAIN_ALBUM_GAIN -7.50 dB\nREM REPLAYGAIN_ALBUM_PEAK 0.99\nFILE \"a.flac\" WAVE\n\
             TRACK 01 AUDIO\nREM REPLAYGAIN_TRACK_GAIN -6.00 dB\nREM DATE 1999\nINDEX 01 00:00:00\n\
             TRACK 02 AUDIO\nINDEX 01 01:00:00\n",
        );
        assert_eq!(sheet.replay_gain.album_gain, Some(-7.5));
        assert_eq!(sheet.replay_gain.album_peak, Some(0.99));
        assert_eq!(sheet.tracks[0].replay_gain.track_gain, Some(-6.0));
        assert_eq!(sheet.tracks[1].replay_gain, ReplayGain::default());
        assert_eq!(sheet.date, None);
    }
}

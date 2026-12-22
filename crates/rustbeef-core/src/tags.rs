//! Artist, title and so on, from the tags inside a file.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::formats::FormatReader;
use symphonia::core::meta::{MetadataRevision, RawValue, StandardTag, Tag};

use crate::ReplayGain;
use crate::replay_gain::number as db;
use crate::text;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub year: Option<u32>,
    pub replay_gain: ReplayGain,
    /// The text of an embedded cue sheet.
    pub cue_sheet: Option<String>,
}

impl Tags {
    /// Takes over what is missing here.
    fn fill_from(&mut self, other: Tags) {
        fn fill<T>(to: &mut Option<T>, from: Option<T>) {
            if to.is_none() {
                *to = from;
            }
        }
        fill(&mut self.title, other.title);
        fill(&mut self.artist, other.artist);
        fill(&mut self.album, other.album);
        fill(&mut self.album_artist, other.album_artist);
        fill(&mut self.genre, other.genre);
        fill(&mut self.track, other.track);
        fill(&mut self.disc, other.disc);
        fill(&mut self.year, other.year);
        fill(&mut self.cue_sheet, other.cue_sheet);
        self.replay_gain = self.replay_gain.or(other.replay_gain);
    }
}

pub(crate) fn read(format: &mut dyn FormatReader, path: &Path) -> Tags {
    let mut metadata = format.metadata();
    let mut tags = Tags::default();
    // ID3v1 cuts everything off after 30 letters, so only use it where nothing else is known.
    let mut old = Tags::default();
    loop {
        if let Some(revision) = metadata.current() {
            let is_old = revision.info.short_name == "id3v1";
            let found = from_revision(revision, is_old);
            if is_old {
                old.fill_from(found)
            } else {
                tags.fill_from(found)
            }
        }
        if metadata.pop().is_none() {
            break;
        }
    }
    tags.fill_from(old);
    // symphonia 0.6 reads the tags of WAV files, but does not hand them out.
    if format.format_info().short_name == "wave" {
        tags.fill_from(wav_info(path).unwrap_or_default());
    }
    tags
}

fn from_revision(revision: &MetadataRevision, bytes: bool) -> Tags {
    let mut tags = Tags::default();
    let per_track = revision.per_track.iter().flat_map(|t| &t.metadata.tags);
    for tag in revision.media.tags.iter().chain(per_track) {
        add(&mut tags, tag, bytes);
    }
    tags
}

fn add(tags: &mut Tags, tag: &Tag, bytes: bool) {
    // Repeated tags are several artists, genres...
    let join = |to: &mut Option<String>, value: &str| {
        // Repaired first: a part of a letter can look like a space.
        let value = repair(value.trim_matches('\0'), bytes);
        let value = value
            .trim_matches(|c: char| c == '\0' || c.is_whitespace())
            .to_owned();
        if value.is_empty() {
            return;
        }
        match to {
            Some(text) if *text != value => {
                text.push_str(", ");
                text.push_str(&value);
            }
            Some(_) => {}
            None => *to = Some(value),
        }
    };
    let number = |n: u64| u32::try_from(n).ok().filter(|&n| n > 0);
    let gain = &mut tags.replay_gain;
    match &tag.std {
        Some(StandardTag::TrackTitle(s)) => join(&mut tags.title, s),
        Some(StandardTag::Artist(s)) => join(&mut tags.artist, s),
        Some(StandardTag::Album(s)) => join(&mut tags.album, s),
        Some(StandardTag::AlbumArtist(s)) => join(&mut tags.album_artist, s),
        Some(StandardTag::Genre(s)) => join(&mut tags.genre, s),
        Some(StandardTag::TrackNumber(n)) => tags.track = tags.track.or(number(*n)),
        Some(StandardTag::DiscNumber(n)) => tags.disc = tags.disc.or(number(*n)),
        Some(StandardTag::RecordingYear(y) | StandardTag::ReleaseYear(y)) => {
            tags.year = tags.year.or(number(u64::from(*y)));
        }
        Some(StandardTag::ReplayGainTrackGain(s)) => gain.track_gain = gain.track_gain.or(db(s)),
        Some(StandardTag::ReplayGainTrackPeak(s)) => gain.track_peak = gain.track_peak.or(db(s)),
        Some(StandardTag::ReplayGainAlbumGain(s)) => gain.album_gain = gain.album_gain.or(db(s)),
        Some(StandardTag::ReplayGainAlbumPeak(s)) => gain.album_peak = gain.album_peak.or(db(s)),
        // The TDAT of ID3v2.3 is only day and month.
        Some(StandardTag::RecordingDate(s) | StandardTag::ReleaseDate(s))
            if tag.raw.key != "TDAT" =>
        {
            tags.year = tags.year.or(year(s));
        }
        _ if tag.raw.key.eq_ignore_ascii_case("cuesheet") => {
            if let RawValue::String(s) = &tag.raw.value {
                tags.cue_sheet = Some(s.to_string());
            }
        }
        _ => {}
    }
}

pub(crate) fn year(date: &str) -> Option<u32> {
    let digits = date.trim().get(..4)?;
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
        .filter(|&y| y > 0)
}

/// Undoes the damage when text in another encoding is stored in a tag that claims to be
/// Latin-1, as many old programs did. `bytes`: the tag has no encoding, so guess.
fn repair(value: &str, bytes: bool) -> String {
    let raw: Option<Vec<u8>> = value
        .chars()
        .map(|c| u8::try_from(u32::from(c)).ok())
        .collect();
    match raw {
        Some(raw) if !raw.is_ascii() => match String::from_utf8(raw) {
            Ok(text) => text,
            Err(e) if bytes => text::decode(e.as_bytes(), text::locale_country().as_deref()),
            Err(_) => value.to_owned(),
        },
        _ => value.to_owned(),
    }
}

/// The INFO list of a WAV file.
fn wav_info(path: &Path) -> std::io::Result<Tags> {
    let mut file = File::open(path)?;
    let mut tags = Tags::default();
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" {
        return Ok(tags);
    }
    let mut chunk = [0; 8];
    while file.read_exact(&mut chunk).is_ok() {
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let next = i64::from(size) + i64::from(size % 2);
        if &chunk[..4] != b"LIST" || size > 1 << 20 {
            file.seek(SeekFrom::Current(next))?;
            continue;
        }
        let mut list = vec![0; next as usize];
        file.read_exact(&mut list)?;
        if let Some(entries) = list.strip_prefix(b"INFO") {
            info_entries(entries, &mut tags);
        }
    }
    Ok(tags)
}

fn info_entries(mut entries: &[u8], tags: &mut Tags) {
    while let Some((head, rest)) = entries.split_at_checked(8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let value = &rest[..size.min(rest.len())];
        entries = &rest[(size + size % 2).min(rest.len())..];
        let value = text::decode(value, text::locale_country().as_deref());
        let value = value
            .trim_matches(|c: char| c == '\0' || c.is_whitespace())
            .to_owned();
        if value.is_empty() {
            continue;
        }
        match &head[..4] {
            b"INAM" => tags.title = Some(value),
            b"IART" => tags.artist = Some(value),
            b"IPRD" => tags.album = Some(value),
            b"IGNR" => tags.genre = Some(value),
            b"ICRD" => tags.year = year(&value),
            b"IPRT" | b"ITRK" => {
                tags.track = value.split('/').next().and_then(|n| n.trim().parse().ok());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mislabelled_text_is_repaired_and_good_text_is_not_touched() {
        let as_latin1 = |bytes: &[u8]| bytes.iter().map(|&b| char::from(b)).collect::<String>();
        assert_eq!(repair(&as_latin1("Płyta".as_bytes()), false), "Płyta");
        for good in ["Björk", "Señor", "Płyta", "Кино", "plain"] {
            assert_eq!(repair(good, false), good);
        }
    }

    #[test]
    fn years() {
        assert_eq!(year("1998-05-17"), Some(1998));
        assert_eq!(year("1998"), Some(1998));
        assert_eq!(year("98"), None);
        assert_eq!(year("żółć"), None);
    }
}

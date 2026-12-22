//! What encoders of AAC add around the sound, so that it can be cut off again. MP4 files tell it
//! in their edit list or in a tag of iTunes; symphonia reads neither.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// In frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Trim {
    /// To be left out at the beginning.
    pub delay: u32,
    /// What is meant to be heard after that.
    pub frames: u64,
}

/// The index of a file with hours of sound has a few megabytes.
const LARGEST: u64 = 64 << 20;

/// None if the file does not tell, or if it makes no sense.
pub(crate) fn trim(path: &Path, rate: u32) -> Option<Trim> {
    parse(&index(path)?, rate)
}

/// The content of "moov".
fn index(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    loop {
        let mut head = [0; 8];
        file.read_exact(&mut head).ok()?;
        let mut size = u64::from(number(&head[..4])? as u32);
        let mut head_size = 8;
        if size == 1 {
            let mut large = [0; 8];
            file.read_exact(&mut large).ok()?;
            size = u64::from_be_bytes(large);
            head_size = 16;
        }
        let rest = size.checked_sub(head_size)?;
        if &head[4..] == b"moov" {
            let mut content = Vec::new();
            file.take(rest.min(LARGEST))
                .read_to_end(&mut content)
                .ok()?;
            return Some(content);
        }
        file.seek(SeekFrom::Current(i64::try_from(rest).ok()?))
            .ok()?;
    }
}

fn parse(moov: &[u8], rate: u32) -> Option<Trim> {
    let sound = atoms(moov).find_map(|(name, trak)| {
        let media = (name == *b"trak").then(|| atom(trak, b"mdia"))??;
        (atom(media, b"hdlr")?.get(8..12)? == b"soun").then_some((trak, media))
    });
    let (trak, media) = sound?;
    let (scale, length) = times(atom(media, b"mdhd")?)?;
    if scale != u64::from(rate) {
        return None;
    }
    let trim = itunes(moov).or_else(|| {
        let (movie_scale, _) = times(atom(moov, b"mvhd")?)?;
        let (duration, start) = first_edit(atom(atom(trak, b"edts")?, b"elst")?)?;
        // Often it is only given in milliseconds. Rather keep a bit too much than cut off music.
        let duration = u128::from(duration) + u128::from(movie_scale < scale);
        let most = duration * u128::from(rate) / u128::from(movie_scale.max(1));
        Some(Trim {
            delay: u32::try_from(start).ok()?,
            frames: length
                .checked_sub(start)?
                .min(u64::try_from(most).unwrap_or(u64::MAX)),
        })
    })?;
    // More than a second would be something else.
    (trim.frames > 0 && trim.delay <= rate).then_some(trim)
}

/// Splits into names and contents.
fn atoms(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = number(data.get(..4)?)? as usize;
        let name = data.get(4..8)?.try_into().ok()?;
        let content = data.get(8..size)?;
        data = &data[size..];
        Some((name, content))
    })
}

fn atom<'a>(data: &'a [u8], wanted: &[u8; 4]) -> Option<&'a [u8]> {
    atoms(data).find_map(|(name, content)| (name == *wanted).then_some(content))
}

fn number(bytes: &[u8]) -> Option<u64> {
    let digits = matches!(bytes.len(), 4 | 8).then_some(bytes)?;
    Some(digits.iter().fold(0, |n, &b| n << 8 | u64::from(b)))
}

/// Ticks per second, and the length in ticks, of "mvhd" and "mdhd".
fn times(content: &[u8]) -> Option<(u64, u64)> {
    if content.first()? == &1 {
        Some((number(content.get(20..24)?)?, number(content.get(24..32)?)?))
    } else {
        Some((number(content.get(12..16)?)?, number(content.get(16..20)?)?))
    }
}

/// The duration and the start of the first part that is not just silence.
fn first_edit(content: &[u8]) -> Option<(u64, u64)> {
    let size = if content.first()? == &1 { 8 } else { 4 };
    let entries = content.get(8..)?.chunks_exact(size * 2 + 4);
    let nothing = if size == 8 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    entries
        .filter_map(|e| Some((number(&e[..size])?, number(&e[size..size * 2])?)))
        .find(|(_, start)| *start != nothing)
}

/// " 00000000 00000840 000001CA 00000000003F31F6 ...": nothing, delay, padding, length.
fn itunes(moov: &[u8]) -> Option<Trim> {
    let after = |data: &'_ [u8], what: &[u8]| {
        let at = data.windows(what.len()).position(|w| w == what)?;
        Some(at + what.len())
    };
    let rest = &moov[after(moov, b"iTunSMPB")?..];
    let text = rest.get(after(rest.get(..64.min(rest.len()))?, b"data")? + 8..)?;
    let text = std::str::from_utf8(text.get(..56.min(text.len()))?).ok()?;
    let mut fields = text.split_whitespace().skip(1);
    let mut field = || u64::from_str_radix(fields.next()?, 16).ok();
    let delay = u32::try_from(field()?).ok()?;
    field()?;
    Some(Trim {
        delay,
        frames: field()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(name: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = (content.len() as u32 + 8).to_be_bytes();
        [&size, &name[..], content].concat()
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    /// 1000 ticks per second in the film, and 44100 in the sound.
    fn movie(edits: &[u8], more: &[u8]) -> Vec<u8> {
        let media = [
            make(b"mdhd", &words(&[0, 0, 0, 44_100, 133_324])),
            make(b"hdlr", &[&words(&[0, 0])[..], b"soun"].concat()),
        ];
        let trak = [edits.to_vec(), make(b"mdia", &media.concat())].concat();
        [
            make(b"mvhd", &words(&[0, 0, 0, 1000, 3000])),
            make(b"trak", &trak),
            more.to_vec(),
        ]
        .concat()
    }

    #[test]
    fn both_ways_to_tell() {
        let edits = make(b"elst", &words(&[0, 2, 50, u32::MAX, 1, 3000, 1024, 1]));
        let edits = make(b"edts", &edits);
        let trim = |delay, frames| Some(Trim { delay, frames });
        assert_eq!(parse(&movie(&edits, &[]), 44_100), trim(1024, 132_300));
        let text = b" 00000000 00000840 000001CA 0000000000020001 00000000 00000000 00000000";
        let data = make(b"data", &[&words(&[1, 0])[..], text].concat());
        let tag = [make(b"name", b"\0\0\0\0iTunSMPB"), data].concat();
        assert_eq!(parse(&movie(&edits, &tag), 44_100), trim(2112, 0x20001));
        // Nothing is told, another rate, or cut off anywhere.
        assert_eq!(parse(&movie(&[], &[]), 44_100), None);
        assert_eq!(parse(&movie(&edits, &[]), 48_000), None);
        let whole = movie(&edits, &tag);
        for end in 0..whole.len() {
            let _ = parse(&whole[..end], 44_100);
        }
    }
}

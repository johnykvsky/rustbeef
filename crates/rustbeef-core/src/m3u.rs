//! M3U playlists.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::playlist::Item;
use crate::store::write_atomically;
use crate::text::{decode, locale_country};

/// The files in the list, whether they exist or not. Internet addresses are left out.
pub fn read(path: &Path) -> io::Result<Vec<PathBuf>> {
    let path = std::path::absolute(path)?;
    let dir = path.parent().unwrap_or(Path::new("/"));
    let bytes = std::fs::read(&path)?;
    // Names as they are on disk come first; they need not be valid text.
    let text = decode(&bytes, locale_country().as_deref());
    let raw: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    let mut files = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let line = line.trim_start_matches('\u{feff}').trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if line.contains("://") {
            files.extend(from_url(line));
            continue;
        }
        let as_bytes = raw.get(i).map(|r| r.strip_suffix(b"\r").unwrap_or(r));
        let candidates = [
            as_bytes.map(|b| dir.join(OsString::from_vec(b.to_vec()))),
            Some(dir.join(line)),
            Some(dir.join(line.trim())),
            Some(dir.join(line.trim().replace('\\', "/"))),
        ];
        let found = candidates.iter().flatten().find(|p| p.exists()).cloned();
        files.push(found.unwrap_or_else(|| dir.join(line)));
    }
    Ok(files)
}

/// None for anything that is not a local file.
pub fn from_url(url: &str) -> Option<PathBuf> {
    let url = url.strip_prefix("file://")?;
    // An optional host name comes before the path.
    let path = &url[url.find('/').unwrap_or(0)..];
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let hex = tail.get(..2).and_then(|h| std::str::from_utf8(h).ok());
        match hex
            .filter(|h| !h.starts_with('+'))
            .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            Some(byte) if first == b'%' => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            _ => {
                bytes.push(first);
                rest = tail;
            }
        }
    }
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

/// The opposite of [`from_url`].
pub fn to_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte.into());
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// Files below the folder of the list are written relative to it, so both can be moved together.
/// The format has no way to name a part of a file: tracks of a cue sheet are saved as the sheet.
pub fn write(path: &Path, items: &[Item]) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    let dir = path.parent().unwrap_or(Path::new("/"));
    let mut out = b"#EXTM3U\n".to_vec();
    let mut last_cue = None;
    for item in items {
        if item.cue.is_some() && item.cue == last_cue {
            continue;
        }
        last_cue.clone_from(&item.cue);
        let file = item.cue.as_ref().unwrap_or(&item.path);
        if item.cue.is_none() {
            let seconds = item.duration.map_or(-1, |d| d.as_secs_f64().round() as i64);
            let name = if item.artist.is_empty() {
                item.title.clone()
            } else {
                format!("{} - {}", item.artist, item.title)
            };
            let name = name.replace(['\n', '\r'], " ");
            out.extend_from_slice(format!("#EXTINF:{seconds},{name}\n").as_bytes());
        }
        let file = file.strip_prefix(dir).unwrap_or(file);
        if file.as_os_str().as_bytes().starts_with(b"#") {
            out.extend_from_slice(b"./");
        }
        out.extend_from_slice(file.as_os_str().as_bytes());
        out.push(b'\n');
    }
    write_atomically(&path, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let path = |url: &str| from_url(&format!("file://{url}")).unwrap();
        assert_eq!(path("/a%20b/%C5%BC.mp3"), Path::new("/a b/ż.mp3"));
        assert_eq!(path("localhost/a"), Path::new("/a"));
        assert_eq!(path("/100%"), Path::new("/100%"));
        assert_eq!(path("/50%zz%+1"), Path::new("/50%zz%+1"));
        assert_eq!(from_url("http://example.org/a.mp3"), None);

        let odd = PathBuf::from(OsString::from_vec(b"/a b/100%/#1?\xff.mp3".to_vec()));
        assert_eq!(to_url(&odd), "file:///a%20b/100%25/%231%3F%FF.mp3");
        assert_eq!(from_url(&to_url(&odd)), Some(odd));
    }
}

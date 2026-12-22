//! Turns files, folders, cue sheets and M3U lists into playlist items.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use crate::cue::{self, Sheet};
use crate::decode::{AudioInfo, Decoder};
use crate::player::CD_FRAMES_PER_SECOND;
use crate::playlist::Item;
use crate::tags::{self, Tags};
use crate::text::{decode, locale_country, natural_cmp};
use crate::{Result, m3u};

#[derive(Debug, Default)]
pub struct Scan {
    pub items: Vec<Item>,
    /// Files that were left out, and why.
    pub problems: Vec<(PathBuf, String)>,
}

fn has_extension(path: &Path, wanted: &[&str]) -> bool {
    let extension = path.extension().and_then(|e| e.to_str());
    extension.is_some_and(|e| wanted.iter().any(|w| e.eq_ignore_ascii_case(w)))
}

/// The endings of the files that can be played.
pub const AUDIO: [&str; 10] = [
    "mp3", "flac", "ogg", "oga", "wav", "wave", "m4a", "aiff", "aif", "aifc",
];

pub fn is_audio(path: &Path) -> bool {
    has_extension(path, &AUDIO)
}

pub fn is_cue(path: &Path) -> bool {
    has_extension(path, &["cue"])
}

pub fn is_m3u(path: &Path) -> bool {
    has_extension(path, &["m3u", "m3u8"])
}

enum Job {
    File(PathBuf),
    Cue(PathBuf, Box<Sheet>, Vec<Option<PathBuf>>),
}

/// Reads everything at these paths. Takes a while for a large folder, so not for the thread
/// that draws the window.
pub fn scan(paths: &[PathBuf]) -> Scan {
    let mut scan = Scan::default();
    let mut jobs = Vec::new();
    let mut seen_dirs = HashSet::new();
    // Files given together belong together: a cue sheet hides its audio file.
    let mut files = Vec::new();
    for path in paths {
        let path = &std::path::absolute(path).unwrap_or_else(|_| path.clone());
        if path.is_dir() {
            plan(&std::mem::take(&mut files), &mut jobs, &mut scan.problems);
            walk(path, &mut seen_dirs, &mut jobs, &mut scan.problems);
        } else if is_m3u(path) {
            match m3u::read(path) {
                Ok(entries) => files.extend(entries),
                Err(e) => scan.problems.push((path.clone(), e.to_string())),
            }
        } else {
            files.push(path.clone());
        }
    }
    plan(&files, &mut jobs, &mut scan.problems);
    for (items, problems) in run(&jobs) {
        scan.items.extend(items);
        scan.problems.extend(problems);
    }
    scan
}

fn walk(
    dir: &Path,
    seen: &mut HashSet<PathBuf>,
    jobs: &mut Vec<Job>,
    problems: &mut Vec<(PathBuf, String)>,
) {
    // Links can lead back to where we came from.
    if dir.canonicalize().is_ok_and(|real| !seen.insert(real)) {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return problems.push((dir.to_owned(), e.to_string())),
    };
    let mut names: Vec<_> = entries
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| !name.as_encoded_bytes().starts_with(b"."))
        .collect();
    names.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let (dirs, files): (Vec<_>, Vec<_>) = names
        .into_iter()
        .map(|name| dir.join(name))
        .partition(|path| path.is_dir());
    let files: Vec<_> = files
        .into_iter()
        .filter(|p| is_audio(p) || is_cue(p))
        .collect();
    plan(&files, jobs, problems);
    for dir in dirs {
        walk(&dir, seen, jobs, problems);
    }
}

/// Decides which files are played on their own and which through a cue sheet.
fn plan(files: &[PathBuf], jobs: &mut Vec<Job>, problems: &mut Vec<(PathBuf, String)>) {
    let mut claimed: HashSet<PathBuf> = HashSet::new();
    let mut sheets: Vec<Option<Job>> = Vec::new();
    for path in files {
        if !is_cue(path) {
            sheets.push(None);
            continue;
        }
        let sheet = match std::fs::read(path) {
            Ok(bytes) => cue::parse(&decode(&bytes, locale_country().as_deref())),
            Err(e) => {
                problems.push((path.clone(), e.to_string()));
                sheets.push(None);
                continue;
            }
        };
        let found = cue::find_files(path, &sheet);
        let known: Vec<_> = found.iter().flatten().cloned().collect();
        if known.is_empty() {
            problems.push((path.clone(), "its audio file is missing".into()));
            sheets.push(None);
        } else if known.iter().all(|file| claimed.contains(file)) {
            // Another cue sheet for the same music.
            sheets.push(None);
        } else {
            claimed.extend(known);
            sheets.push(Some(Job::Cue(path.clone(), Box::new(sheet), found)));
        }
    }
    for (path, sheet) in files.iter().zip(sheets) {
        match sheet {
            Some(job) => jobs.push(job),
            None if is_cue(path) || claimed.contains(path) => {}
            None => jobs.push(Job::File(path.clone())),
        }
    }
}

type Outcome = (Vec<Item>, Vec<(PathBuf, String)>);

/// Reads the files on several threads and returns the results in order.
fn run(jobs: &[Job]) -> Vec<Outcome> {
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(8)
        .min(jobs.len());
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::with_capacity(jobs.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some((i, job)) = {
                    let i = next.fetch_add(1, Relaxed);
                    jobs.get(i).map(|job| (i, job))
                } {
                    let outcome = read(job);
                    if let Ok(mut done) = done.lock() {
                        done.push((i, outcome));
                    }
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_default();
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, outcome)| outcome).collect()
}

fn read_file(path: &Path) -> Result<(AudioInfo, Tags)> {
    let mut decoder = Decoder::open(path)?;
    let tags = decoder.tags();
    Ok((decoder.info().clone(), tags))
}

fn read(job: &Job) -> Outcome {
    match job {
        Job::File(path) => match read_file(path) {
            Ok((info, tags)) => {
                let sheet = tags
                    .cue_sheet
                    .as_deref()
                    .map(cue::parse)
                    .filter(|s| !s.tracks.is_empty());
                match sheet {
                    // It can only mean the file it is in, whatever name it gives.
                    Some(sheet) => {
                        let source = [Some((path.clone(), info, tags))];
                        cue_items(path, &sheet, |_| 0, &source)
                    }
                    None => (vec![file_item(path, info, tags)], Vec::new()),
                }
            }
            Err(e) => (Vec::new(), vec![(path.clone(), e.to_string())]),
        },
        Job::Cue(path, sheet, found) => {
            let mut problems = Vec::new();
            let sources: Vec<Option<Source>> = found
                .iter()
                .zip(&sheet.files)
                .map(|(file, name)| {
                    let Some(file) = file else {
                        problems.push((path.clone(), format!("“{name}” is missing")));
                        return None;
                    };
                    match read_file(file) {
                        Ok((info, tags)) => Some((file.clone(), info, tags)),
                        Err(e) => {
                            problems.push((file.clone(), e.to_string()));
                            None
                        }
                    }
                })
                .collect();
            let (items, more) = cue_items(path, sheet, |file| file, &sources);
            problems.extend(more);
            (items, problems)
        }
    }
}

type Source = (PathBuf, AudioInfo, Tags);

fn file_item(path: &Path, info: AudioInfo, tags: Tags) -> Item {
    let name = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Item {
        path: path.to_owned(),
        title: tags.title.unwrap_or(name),
        artist: tags
            .artist
            .or_else(|| tags.album_artist.clone())
            .unwrap_or_default(),
        album: tags.album.unwrap_or_default(),
        album_artist: tags.album_artist.unwrap_or_default(),
        genre: tags.genre.unwrap_or_default(),
        track: tags.track,
        disc: tags.disc,
        year: tags.year,
        duration: info.frames.map(|frames| length(frames, info.sample_rate)),
        info,
        ..Default::default()
    }
}

fn cue_items(
    cue: &Path,
    sheet: &Sheet,
    source_of: impl Fn(usize) -> usize,
    sources: &[Option<Source>],
) -> Outcome {
    let mut items = Vec::new();
    let mut problems = Vec::new();
    for track in &sheet.tracks {
        let Some(Some((path, info, tags))) = sources.get(source_of(track.file)) else {
            continue;
        };
        let total = info.frames.map(|f| length(f, info.sample_rate));
        let start = Duration::from_nanos(track.start * 1_000_000_000 / CD_FRAMES_PER_SECOND);
        if total.is_some_and(|total| start >= total) {
            let text = format!("track {} starts after the end of the file", track.number);
            problems.push((cue.to_owned(), text));
            continue;
        }
        let end = track
            .end
            .map(|e| Duration::from_nanos(e * 1_000_000_000 / CD_FRAMES_PER_SECOND));
        let end = match (end, total) {
            (Some(end), Some(total)) => Some(end.min(total)),
            (end, total) => end.or(total),
        };
        // A file with one track has tags for that track, which are better than the sheet: they
        // can be edited. The tags of a file with many tracks are about the album.
        let own_file = sheet.tracks.iter().filter(|t| t.file == track.file).count() == 1;
        let own = if own_file {
            tags.clone()
        } else {
            Tags::default()
        };
        let performer = track.performer.clone().or_else(|| sheet.performer.clone());
        items.push(Item {
            path: path.clone(),
            cue: Some(cue.to_owned()),
            start: track.start,
            end: track.end,
            title: own
                .title
                .or_else(|| track.title.clone())
                .unwrap_or_else(|| format!("Track {:02}", track.number)),
            artist: own
                .artist
                .or(performer)
                .or_else(|| tags.artist.clone())
                .unwrap_or_default(),
            album: sheet
                .title
                .clone()
                .or_else(|| tags.album.clone())
                .unwrap_or_default(),
            album_artist: sheet
                .performer
                .clone()
                .or_else(|| tags.album_artist.clone())
                .unwrap_or_default(),
            genre: sheet
                .genre
                .clone()
                .or_else(|| tags.genre.clone())
                .unwrap_or_default(),
            track: Some(track.number).filter(|&n| n > 0),
            disc: sheet.disc.or(tags.disc),
            year: sheet.date.as_deref().and_then(tags::year).or(tags.year),
            duration: end.map(|end| end.saturating_sub(start)),
            info: info.clone(),
            replay_gain: track.replay_gain.or(sheet.replay_gain),
            ..Default::default()
        });
    }
    (items, problems)
}

fn length(frames: u64, rate: u32) -> Duration {
    let nanos = u128::from(frames) * 1_000_000_000 / u128::from(rate.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

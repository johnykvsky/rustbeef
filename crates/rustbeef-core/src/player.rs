//! Plays tracks without gaps on a thread of its own.
//!
//! The player knows the current track and the next one, not the playlist: whoever owns it
//! answers every [`Event::Started`] with [`Player::set_next`].

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering::*;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtrb::{Producer, RingBuffer};

use crate::decode::Decoder;
use crate::output::{Opened, Output, SoundCard};
use crate::render::{Renderer, Shared, SharedRenderer};
use crate::resample::Resampler;
use crate::{ReplayGain, ReplayGainMode, Result};

/// Cue sheets count time in frames of a CD, 75 per second.
pub const CD_FRAMES_PER_SECOND: u64 = 75;

/// A file or, with a cue sheet, a part of one.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// Chosen by the caller, and returned in events.
    pub id: u64,
    pub path: PathBuf,
    /// In CD frames.
    pub start: u64,
    /// In CD frames. None: up to the end of the file.
    pub end: Option<u64>,
    /// Goes before the tags of the file.
    pub replay_gain: ReplayGain,
}

impl Track {
    pub fn file(id: u64, path: impl Into<PathBuf>) -> Self {
        Self {
            id,
            path: path.into(),
            start: 0,
            end: None,
            replay_gain: ReplayGain::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// This track can be heard now.
    Started(u64),
    /// The last track is over and there was no next one.
    Finished,
    /// This track could not be started. The player is stopped.
    CannotPlay(u64, String),
    /// This track cannot be played, or not to its end. The player goes on with the next one.
    TrackError(u64, String),
    /// There is no sound output. The player is paused.
    OutputError(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub state: PlayState,
    pub track: Option<u64>,
    pub position: Duration,
    pub duration: Option<Duration>,
    /// While the output is open.
    pub signal: Option<Signal>,
}

/// What happens to the sound on its way out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signal {
    pub source_rate: u32,
    /// None: a lossy format, which has no such number.
    pub source_bits: Option<u32>,
    pub output_rate: u32,
    /// None: floating point.
    pub output_bits: Option<u32>,
    /// Straight to the device. Otherwise a sound server follows, and may change it as well.
    pub exclusive: bool,
    /// More than two channels became two.
    pub mixed_down: bool,
    /// By ReplayGain.
    pub gain_changed: bool,
    pub volume_changed: bool,
}

impl Signal {
    pub fn converted(&self) -> bool {
        self.source_rate != self.output_rate
    }

    /// Fewer bits go out than are in the file. We keep 24 at most.
    pub fn bits_reduced(&self) -> bool {
        self.source_bits
            .is_some_and(|bits| bits > self.output_bits.unwrap_or(24).min(24))
    }

    /// The device gets exactly the numbers that are in the file.
    pub fn bit_perfect(&self) -> bool {
        let changed = self.converted()
            || self.bits_reduced()
            || self.mixed_down
            || self.gain_changed
            || self.volume_changed;
        self.exclusive && self.source_bits.is_some() && !changed
    }
}

enum Command {
    Play {
        track: Track,
        at: Duration,
        paused: bool,
    },
    SetNext(Option<Track>),
    Pause,
    Resume,
    Stop,
    Seek(Duration),
    OutputLost(u32),
    SetVolume(f32),
    SetDevice(Option<String>, f32),
    SetReplayGain(ReplayGainMode),
    /// Answers when all commands before it are done.
    #[cfg(test)]
    Sync(Sender<()>),
    Quit,
}

pub struct Player {
    commands: Sender<Command>,
    events: Receiver<Event>,
    status: Arc<Mutex<Status>>,
    thread: Option<JoinHandle<()>>,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    /// Plays on the default sound card, which is opened when needed.
    pub fn new() -> Self {
        Self::with_output(|| Box::new(SoundCard::default()))
    }

    /// Plays in real time, but nothing is heard. For tests of programs.
    #[cfg(feature = "silent")]
    pub fn silent() -> Self {
        Self::with_output(|| Box::new(crate::output::Silence::default()))
    }

    pub(crate) fn with_output(make: impl FnOnce() -> Box<dyn Output> + Send + 'static) -> Self {
        let (commands, rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = Arc::new(Shared::default());
        shared.gain.store(1f32.to_bits(), Relaxed);
        let thread = {
            let (tx, status) = (commands.clone(), status.clone());
            std::thread::Builder::new()
                .name("player".into())
                .spawn(move || Engine::new(tx, event_tx, status, shared, make()).run(&rx))
                .expect("cannot start a thread")
        };
        Self {
            commands,
            events,
            status,
            thread: Some(thread),
        }
    }

    /// Plays this track now. Forgets the next one.
    pub fn play(&self, track: Track) {
        self.send(Command::Play {
            track,
            at: Duration::ZERO,
            paused: false,
        });
    }

    /// Gets a track ready at a position, without playing it.
    pub fn load_paused(&self, track: Track, at: Duration) {
        self.send(Command::Play {
            track,
            at,
            paused: true,
        });
    }

    /// What follows the current track. Can be changed until it is heard.
    pub fn set_next(&self, track: Option<Track>) {
        self.send(Command::SetNext(track));
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn resume(&self) {
        self.send(Command::Resume);
    }

    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    pub fn seek(&self, to: Duration) {
        self.send(Command::Seek(to));
    }

    /// From 0 to 1, spread the way loudness is heard.
    pub fn set_volume(&self, volume: f32) {
        self.send(Command::SetVolume(volume));
    }

    /// Opens this device directly, or uses the sound server again. Each needs a volume of its
    /// own, and must never be heard with that of the other.
    pub fn set_device(&self, device: Option<String>, volume: f32) {
        self.send(Command::SetDevice(device, volume));
    }

    pub fn set_replay_gain(&self, mode: ReplayGainMode) {
        self.send(Command::SetReplayGain(mode));
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| *s).unwrap_or_default()
    }

    pub fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The track that is being decoded, up to a second ahead of what is heard.
struct Feed {
    decoder: Decoder,
    track: Track,
    end: u64,
    /// What the samples are multiplied with.
    gain: f32,
}

/// Where in the output a track begins.
struct Mark {
    at: u64,
    track: Track,
    /// Position in the track at that point.
    offset: Duration,
    duration: Option<Duration>,
    announced: bool,
    source: Source,
}

/// What `Signal` tells about the file.
#[derive(Clone, Copy)]
struct Source {
    rate: u32,
    bits: Option<u32>,
    mixed_down: bool,
    gain_changed: bool,
}

/// In samples: a second at 192 kHz.
const RING_SIZE: usize = 2 * 192_000;
/// Conversion can make peaks a little higher than they were, and loud music has no room for
/// that. 1 dB lower, nothing clips.
const HEADROOM: f32 = 0.891_250_9;
const BLOCK_FRAMES: usize = 4096;
const TICK: Duration = Duration::from_millis(20);
/// Let go of the sound card after being paused for this long.
const IDLE: Duration = Duration::from_secs(3);

struct Engine {
    commands: Sender<Command>,
    events: Sender<Event>,
    status: Arc<Mutex<Status>>,
    shared: Arc<Shared>,
    renderer: SharedRenderer,
    ring: Producer<f32>,
    output: Box<dyn Output>,
    output_open: bool,
    /// Counts openings, to ignore errors of an output that is already closed.
    output_number: u32,
    opened: Opened,
    /// Of the output, or of the current file while the output is closed.
    rate: u32,
    replay_gain: ReplayGainMode,
    idle_since: Instant,

    state: PlayState,
    feed: Option<Feed>,
    next: Option<Track>,
    /// The next track needs another rate: let this one end, then open the output again.
    switch: bool,
    marks: VecDeque<Mark>,
    resampler: Option<Resampler>,
    /// The output frame at which `resampler` started.
    resampler_start: u64,
    /// Converted, but not in the ring buffer yet.
    pending: Vec<f32>,
    pending_done: usize,
    block: Vec<f32>,
    /// Frames put into the ring buffer.
    written: u64,
}

impl Engine {
    fn new(
        commands: Sender<Command>,
        events: Sender<Event>,
        status: Arc<Mutex<Status>>,
        shared: Arc<Shared>,
        output: Box<dyn Output>,
    ) -> Self {
        let (ring, consumer) = RingBuffer::new(RING_SIZE);
        let renderer = Arc::new(Mutex::new(Renderer::new(shared.clone(), consumer)));
        Self {
            commands,
            events,
            status,
            shared,
            renderer,
            ring,
            output,
            output_open: false,
            output_number: 0,
            opened: Opened::default(),
            rate: 0,
            replay_gain: ReplayGainMode::Off,
            idle_since: Instant::now(),
            state: PlayState::Stopped,
            feed: None,
            next: None,
            switch: false,
            marks: VecDeque::new(),
            resampler: None,
            resampler_start: 0,
            pending: Vec::new(),
            pending_done: 0,
            block: Vec::new(),
            written: 0,
        }
    }

    fn run(mut self, commands: &Receiver<Command>) {
        loop {
            if self.state != PlayState::Stopped {
                self.fill(self.rate, false);
            }
            self.update();
            let command = if self.state == PlayState::Playing {
                commands.recv_timeout(TICK)
            } else if self.output_open {
                commands.recv_timeout(IDLE.saturating_sub(self.idle_since.elapsed()))
            } else {
                commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match command {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(command) => {
                    self.handle(command);
                    // Dragging the seek bar sends many: only decode after the last one.
                    while let Ok(command) = commands.try_recv() {
                        if matches!(command, Command::Quit) {
                            self.output.close();
                            return;
                        }
                        self.handle(command);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.state != PlayState::Playing && self.idle_since.elapsed() >= IDLE {
                        self.close_output();
                    }
                }
            }
        }
        self.output.close();
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Play { track, at, paused } => {
                self.next = None;
                self.start(track, at, false, !paused);
                if self.feed.is_some() {
                    let playing = !paused && self.output_open;
                    self.set_state(if playing {
                        PlayState::Playing
                    } else {
                        PlayState::Paused
                    });
                }
            }
            Command::SetNext(track) => self.set_next(track),
            Command::Pause if self.state == PlayState::Playing => {
                self.set_state(PlayState::Paused);
            }
            Command::Resume if self.state == PlayState::Paused => {
                if self.open_output() {
                    self.set_state(PlayState::Playing);
                }
            }
            #[cfg(test)]
            Command::Sync(done) => {
                self.update();
                let _ = done.send(());
            }
            Command::SetVolume(volume) => self.set_volume(volume),
            Command::SetDevice(device, volume) => {
                self.update();
                self.fade_out();
                self.close_output();
                self.set_volume(volume);
                self.output.select(device);
                if self.state != PlayState::Stopped {
                    self.restart_at(None);
                }
            }
            Command::SetReplayGain(mode) => {
                self.replay_gain = mode;
                if self.state != PlayState::Stopped {
                    self.restart_at(None);
                }
            }
            Command::Stop => self.stop(),
            Command::Seek(to) => {
                if self.state != PlayState::Stopped {
                    self.restart_at(Some(to));
                }
            }
            Command::OutputLost(number) if self.output_open && number == self.output_number => {
                self.close_output();
                if self.state == PlayState::Playing {
                    self.open_output();
                }
            }
            _ => {}
        }
    }

    fn set_volume(&self, volume: f32) {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.shared.gain.store(volume.powi(3).to_bits(), Relaxed);
    }

    fn set_state(&mut self, state: PlayState) {
        self.state = state;
        self.idle_since = Instant::now();
        self.shared
            .playing
            .store(state == PlayState::Playing, Release);
    }

    fn event(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Opens the output if it is not. On failure pauses and tells why.
    fn open_output(&mut self) -> bool {
        if self.output_open {
            return true;
        }
        let old = self.rate;
        let source_rate = self.marks.front().map_or(old, |mark| mark.source.rate);
        if self.open_for(source_rate) && old != self.rate && !self.marks.is_empty() {
            // What is already converted has the wrong rate.
            self.restart_from(old, None);
        }
        self.output_open
    }

    fn open_for(&mut self, source_rate: u32) -> bool {
        self.output_number += 1;
        let (commands, number) = (self.commands.clone(), self.output_number);
        let lost = Box::new(move || {
            let _ = commands.send(Command::OutputLost(number));
        });
        match self.output.open(source_rate, self.renderer.clone(), lost) {
            Ok(opened) => {
                self.output_open = true;
                self.opened = opened;
                self.rate = opened.rate;
                true
            }
            Err(e) => {
                if self.state == PlayState::Playing {
                    self.set_state(PlayState::Paused);
                }
                self.event(Event::OutputError(e.to_string()));
                false
            }
        }
    }

    fn close_output(&mut self) {
        self.output.close();
        self.closed();
    }

    fn closed(&mut self) {
        self.output_open = false;
        self.shared
            .playing
            .store(self.state == PlayState::Playing, Release);
        self.flush_if_closed();
    }

    /// Lets the sound that is on its way fade out first, instead of cutting it off.
    /// It has to be closed right after this.
    fn fade_out(&mut self) {
        if self.output_open && self.state == PlayState::Playing && !self.opened.latency.is_zero() {
            self.shared.playing.store(false, Release);
            std::thread::sleep(self.opened.latency + Duration::from_millis(60));
        }
    }

    /// Without an output nobody else would do it.
    fn flush_if_closed(&self) {
        if !self.output_open
            && let Ok(mut renderer) = self.renderer.lock()
        {
            renderer.flush_now();
        }
    }

    fn stop(&mut self) {
        self.next = None;
        self.drop_queued(true);
        self.set_state(PlayState::Stopped);
    }

    /// Throws away everything that is not heard yet.
    fn drop_queued(&mut self, fade_in: bool) {
        self.feed = None;
        self.switch = false;
        self.marks.clear();
        self.resampler = None;
        self.pending.clear();
        self.pending_done = 0;
        self.shared.flush(self.written, fade_in);
        self.flush_if_closed();
    }

    /// Makes the output stop and throw away the old sound, so that there is room for the new.
    fn wait_for_flush(&self) {
        self.shared.playing.store(false, Release);
        let start = Instant::now();
        // Without a latency nothing runs by itself.
        while self.output_open
            && !self.opened.latency.is_zero()
            && self.shared.consumed.load(Acquire) < self.written
            && start.elapsed() < Duration::from_millis(250)
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Replaces everything by this track. `again` if the caller already knows it started.
    /// Opens the output if it is needed now, with the rate that suits the track.
    fn start(&mut self, track: Track, at: Duration, again: bool, play: bool) {
        self.drop_queued(at > Duration::ZERO);
        self.wait_for_flush();
        let id = track.id;
        let result = Decoder::open(&track.path).and_then(|decoder| {
            let rate = decoder.info().sample_rate;
            if self.output_open && self.output.rate_for(rate) != self.rate {
                self.fade_out();
                if play {
                    self.output.close_for_now();
                    self.closed();
                } else {
                    self.close_output();
                }
            }
            if play && !self.output_open {
                self.open_for(rate);
            }
            if !self.output_open {
                // Likely the one it will be opened with. If not, this is done again.
                self.rate = rate;
            }
            self.feed_track(decoder, track, at, again)
        });
        // Enough to begin without running dry.
        self.fill(self.rate / 3, true);
        self.shared
            .playing
            .store(self.state == PlayState::Playing, Release);
        if let Err(e) = result {
            self.set_state(PlayState::Stopped);
            self.event(Event::CannotPlay(id, e.to_string()));
        }
    }

    /// The next track goes on right behind the current one, or after a change of the rate.
    fn feed_next(&mut self, track: Track) -> Result<()> {
        // The next track of the same cue sheet: just go on.
        let going_on = self.feed.take().filter(|f| f.track.path == track.path);
        let decoder = match going_on {
            Some(feed) => feed.decoder,
            None => Decoder::open(&track.path)?,
        };
        if self.output.rate_for(decoder.info().sample_rate) != self.rate {
            self.finish_resampler()?;
            self.switch = true;
            self.next = Some(track);
            return Ok(());
        }
        self.feed_track(decoder, track, Duration::ZERO, false)
    }

    /// Starts to decode a track behind what is queued already.
    fn feed_track(
        &mut self,
        mut decoder: Decoder,
        track: Track,
        at: Duration,
        announced: bool,
    ) -> Result<()> {
        let rate = decoder.info().sample_rate;
        let mut gain = 1.0;
        if self.replay_gain != ReplayGainMode::Off {
            let known = track.replay_gain.or(decoder.replay_gain());
            gain = known.factor(self.replay_gain);
        }
        let source = Source {
            rate,
            bits: decoder.info().bits,
            mixed_down: decoder.info().channels > 2,
            gain_changed: gain != 1.0,
        };
        if rate != self.rate {
            gain = gain.min(HEADROOM);
        }
        let start = cd_to_frames(track.start, rate);
        let mut end = track
            .end
            .map_or(u64::MAX, |end| cd_to_frames(end, rate))
            .max(start);
        if let (Some(frames), true) = (decoder.info().frames, track.end.is_some()) {
            end = end.min(frames.max(start));
        }
        let known_end = if end == u64::MAX {
            decoder.info().frames
        } else {
            Some(end)
        };
        let mut position = start.saturating_add(to_frames(at, rate));
        if let Some(end) = known_end {
            position = position.min(end.max(start));
        }
        decoder.seek(position)?;

        if self
            .resampler
            .as_ref()
            .is_none_or(|r| r.input_rate() != rate)
        {
            self.finish_resampler()?;
            self.resampler_start = self.queued();
            self.resampler = Some(Resampler::new(rate, self.rate)?);
        }
        let converted = self.resampler.as_ref().map_or(0, |r| r.out_len());
        self.marks.push_back(Mark {
            at: self.resampler_start + converted,
            track: track.clone(),
            offset: to_time(position - start, rate),
            duration: known_end.map(|end| to_time(end.saturating_sub(start), rate)),
            announced,
            source,
        });
        self.feed = Some(Feed {
            decoder,
            track,
            end,
            gain,
        });
        Ok(())
    }

    fn set_next(&mut self, track: Option<Track>) {
        if self.state == PlayState::Stopped {
            return;
        }
        // Is another next track already queued behind the current one?
        self.update();
        self.switch = false;
        match self.marks.get(1) {
            Some(queued) if Some(&queued.track) == track.as_ref() => {}
            Some(_) => {
                self.restart_at(None);
                self.next = track;
            }
            None => self.next = track,
        }
    }

    /// Plays the current track from another position, or from where it is.
    fn restart_at(&mut self, to: Option<Duration>) {
        self.restart_from(self.rate, to);
    }

    fn restart_from(&mut self, old_rate: u32, to: Option<Duration>) {
        self.update_marks();
        let Some(mark) = self.marks.front() else {
            return;
        };
        let at = to.unwrap_or_else(|| self.position(mark, old_rate));
        let (track, announced) = (mark.track.clone(), mark.announced);
        // A next track that was queued already has to be queued again.
        if let Some(queued) = self.marks.get(1) {
            self.next = Some(queued.track.clone());
        }
        let state = self.state;
        self.start(track, at, announced, state == PlayState::Playing);
        if self.feed.is_some() && self.state == state {
            self.set_state(state);
        }
    }

    fn position(&self, mark: &Mark, rate: u32) -> Duration {
        let position = mark.offset + to_time(self.shared.heard().saturating_sub(mark.at), rate);
        mark.duration.map_or(position, |d| position.min(d))
    }

    /// All frames so far, in the ring buffer or waiting for it.
    fn queued(&self) -> u64 {
        self.written + (self.pending.len() - self.pending_done) as u64 / 2
    }

    fn finish_resampler(&mut self) -> Result<()> {
        match self.resampler.take() {
            Some(mut resampler) => resampler.finish(&mut self.pending),
            None => Ok(()),
        }
    }

    /// Decodes until this many frames are queued.
    /// At the beginning, the next track may not be known yet.
    fn fill(&mut self, enough: u32, beginning: bool) {
        loop {
            self.push_pending();
            if self.pending_done < self.pending.len() {
                return;
            }
            let ahead = self.written.saturating_sub(self.shared.heard());
            if ahead >= u64::from(enough) {
                return;
            }
            if let Some(feed) = &self.feed {
                let id = feed.track.id;
                match self.decode_some() {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => {
                        self.feed = None;
                        self.event(Event::TrackError(id, e.to_string()));
                    }
                }
            }
            // The current track is decoded to its end. What follows depends on the output.
            if self.switch || !self.output_open || beginning {
                return;
            }
            if let Some(next) = self.next.take() {
                let id = next.id;
                if let Err(e) = self.feed_next(next) {
                    self.feed = None;
                    self.event(Event::TrackError(id, e.to_string()));
                }
                continue;
            }
            // Leave time for a next track before closing the end off.
            if self.resampler.is_some() && ahead < u64::from(self.rate) / 5 {
                self.feed = None;
                if self.finish_resampler().is_ok() {
                    continue;
                }
            }
            return;
        }
    }

    /// False at the end of the track.
    fn decode_some(&mut self) -> Result<bool> {
        let (Some(feed), Some(resampler)) = (&mut self.feed, &mut self.resampler) else {
            return Ok(false);
        };
        let left = feed.end.saturating_sub(feed.decoder.position());
        self.block.clear();
        let max = left.min(BLOCK_FRAMES as u64) as usize;
        if feed.decoder.read(&mut self.block, max)? == 0 {
            return Ok(false);
        }
        if feed.gain != 1.0 {
            self.block.iter_mut().for_each(|s| *s *= feed.gain);
        }
        resampler.process(&self.block, &mut self.pending)?;
        Ok(true)
    }

    fn push_pending(&mut self) {
        // Whole frames only.
        let left = &self.pending[self.pending_done..];
        let n = left.len().min(self.ring.slots()) & !1;
        if n > 0 && self.ring.push_entire_slice(&left[..n]).is_ok() {
            self.pending_done += n;
            self.written += n as u64 / 2;
        }
        if self.pending_done == self.pending.len() {
            self.pending.clear();
            self.pending_done = 0;
        }
    }

    /// Drops the marks of tracks that are over, and announces the one that is heard.
    fn update_marks(&mut self) {
        let heard = self.shared.heard();
        while let Some(mark) = self.marks.front_mut() {
            if mark.at <= heard && !mark.announced {
                mark.announced = true;
                let _ = self.events.send(Event::Started(mark.track.id));
            }
            if self.marks.get(1).is_some_and(|next| next.at <= heard) {
                self.marks.pop_front();
            } else {
                break;
            }
        }
    }

    fn update(&mut self) {
        self.update_marks();
        let over = self.feed.is_none()
            && (self.next.is_none() || self.switch)
            && self.resampler.is_none()
            && self.pending.is_empty()
            && self.shared.heard() >= self.written;
        if self.state == PlayState::Playing && over {
            if let Some(next) = self.next.take() {
                self.start(next, Duration::ZERO, false, true);
                self.update_marks();
            }
            if self.feed.is_none() {
                self.stop();
                self.event(Event::Finished);
            }
        }
        let mark = self.marks.front();
        let volume = f32::from_bits(self.shared.gain.load(Relaxed));
        let signal = mark.filter(|_| self.output_open).map(|mark| Signal {
            source_rate: mark.source.rate,
            source_bits: mark.source.bits,
            output_rate: self.opened.rate,
            output_bits: self.opened.bits,
            exclusive: self.opened.exclusive,
            mixed_down: mark.source.mixed_down,
            gain_changed: mark.source.gain_changed,
            volume_changed: volume != 1.0,
        });
        let status = Status {
            state: self.state,
            track: mark.map(|m| m.track.id),
            position: mark.map_or(Duration::ZERO, |m| self.position(m, self.rate)),
            duration: mark.and_then(|m| m.duration),
            signal,
        };
        if let Ok(mut shared) = self.status.lock() {
            *shared = status;
        }
    }
}

fn cd_to_frames(cd_frames: u64, rate: u32) -> u64 {
    (u128::from(cd_frames) * u128::from(rate) / u128::from(CD_FRAMES_PER_SECOND)) as u64
}

fn to_frames(time: Duration, rate: u32) -> u64 {
    u64::try_from(time.as_nanos() * u128::from(rate) / 1_000_000_000).unwrap_or(u64::MAX)
}

fn to_time(frames: u64, rate: u32) -> Duration {
    // Rounded up, so that `to_frames` gives the same frame again.
    let nanos = (u128::from(frames) * 1_000_000_000).div_ceil(u128::from(rate.max(1)));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Error;

    #[derive(Default)]
    pub(crate) struct FakeState {
        renderer: Option<SharedRenderer>,
        lost: Option<Box<dyn Fn() + Send>>,
        rate: u32,
        /// Takes the rate of every file.
        follows: bool,
        broken: bool,
        openings: u32,
    }

    /// An output that the test pulls from as fast as it can.
    struct Fake(Arc<Mutex<FakeState>>);

    impl Output for Fake {
        fn open(
            &mut self,
            source_rate: u32,
            renderer: SharedRenderer,
            lost: Box<dyn Fn() + Send>,
        ) -> Result<Opened> {
            let rate = self.rate_for(source_rate);
            let mut state = self.0.lock().unwrap();
            if state.broken {
                return Err(Error::Output("broken".into()));
            }
            renderer.lock().unwrap().set_rate(rate);
            state.renderer = Some(renderer);
            state.lost = Some(lost);
            state.openings += 1;
            Ok(Opened {
                rate,
                exclusive: state.follows,
                ..Default::default()
            })
        }

        fn rate_for(&self, source_rate: u32) -> u32 {
            let state = self.0.lock().unwrap();
            if state.follows {
                source_rate
            } else {
                state.rate
            }
        }

        fn select(&mut self, device: Option<String>) {
            self.0.lock().unwrap().follows = device.is_some();
        }

        fn close(&mut self) {
            self.0.lock().unwrap().renderer = None;
        }
    }

    /// A player on such an output.
    pub(crate) fn fake_player(rate: u32) -> (Player, Arc<Mutex<FakeState>>) {
        let output = Arc::new(Mutex::new(FakeState {
            rate,
            ..Default::default()
        }));
        let fake = Fake(output.clone());
        (Player::with_output(|| Box::new(fake)), output)
    }

    /// Takes the sound that is ready, at most 512 frames.
    pub(crate) fn pull(output: &Mutex<FakeState>) -> Vec<f32> {
        let renderer = output.lock().unwrap().renderer.clone();
        let Some(renderer) = renderer else {
            return Vec::new();
        };
        let mut renderer = renderer.lock().unwrap();
        let mut sound = vec![0.0; renderer.buffered().min(512) * 2];
        renderer.render(&mut sound);
        sound
    }

    impl Player {
        /// A test is much faster than a sound card, so it has to wait for the player.
        pub(crate) fn sync(&self) {
            let (tx, rx) = mpsc::channel();
            self.send(Command::Sync(tx));
            rx.recv_timeout(Duration::from_secs(20)).unwrap();
        }
    }

    struct Rig {
        player: Player,
        output: Arc<Mutex<FakeState>>,
        events: Vec<Event>,
    }

    impl Rig {
        fn new(rate: u32) -> Self {
            let (player, output) = fake_player(rate);
            Self {
                player,
                output,
                events: Vec::new(),
            }
        }

        /// Collects sound until `done`, never asking for more than there is.
        fn pull_until(&mut self, mut done: impl FnMut(&[f32], &[Event]) -> bool) -> Vec<f32> {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut sound = Vec::new();
            loop {
                // In step with the player: it has queued all it wants to.
                self.sync();
                while let Ok(event) = self.player.events().try_recv() {
                    self.events.push(event);
                }
                if done(&sound, &self.events) {
                    return sound;
                }
                assert!(
                    Instant::now() < deadline,
                    "stuck; events: {:?}",
                    self.events
                );
                let block = pull(&self.output);
                sound.extend(&block);
                if block.is_empty() || self.player.status().state != PlayState::Playing {
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        }

        fn play_all(&mut self, tracks: &[Track]) -> Vec<f32> {
            self.player.play(tracks[0].clone());
            let mut rest = tracks[1..].iter();
            let player_events = &mut 0;
            let mut sound = Vec::new();
            // Answer each Started with the next track, like the playlist will.
            loop {
                let seen = *player_events;
                sound.extend(self.pull_until(|_, events| events.len() > seen));
                *player_events += 1;
                match &self.events[seen] {
                    Event::Started(_) => {
                        self.player.set_next(rest.next().cloned());
                        self.sync();
                    }
                    Event::Finished => return sound,
                    other => panic!("{other:?}"),
                }
            }
        }

        fn sync(&self) {
            self.player.sync();
        }

        fn wait(&self, what: impl Fn(Status) -> bool) -> Status {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let status = self.player.status();
                if what(status) {
                    return status;
                }
                assert!(Instant::now() < deadline, "stuck at {status:?}");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    pub(crate) fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    fn decoded(name: &str) -> Vec<f32> {
        let mut decoder = Decoder::open(fixture(name)).unwrap();
        let mut out = Vec::new();
        while decoder.read(&mut out, 10_000).unwrap() > 0 {}
        out
    }

    fn part(id: u64, name: &str, start: u64, end: Option<u64>) -> Track {
        Track {
            id,
            path: fixture(name),
            start,
            end,
            replay_gain: ReplayGain::default(),
        }
    }

    fn worst(a: &[f32], b: &[f32]) -> f32 {
        a.iter()
            .zip(b)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max)
    }

    /// `assert_eq` would print every sample.
    #[track_caller]
    fn assert_same(sound: &[f32], want: &[f32], what: &str) {
        let first = sound.iter().zip(want).position(|(a, b)| a != b);
        let off = worst(sound, want);
        assert!(
            first.is_none() && sound.len() == want.len(),
            "{what}: {} samples, not {}; first difference at {first:?}, worst {off}",
            sound.len(),
            want.len(),
        );
    }

    #[test]
    fn split_files_join_without_a_gap() {
        let whole = decoded("full.wav");
        // Lossy codecs are off by some noise, but a gap or a shift would be off by up to 0.8.
        for (kind, tolerance) in [("flac", 0.0), ("ogg", 0.05), ("mp3", 0.05), ("m4a", 0.1)] {
            let mut rig = Rig::new(44_100);
            let tracks = [
                Track::file(1, fixture(&format!("a.{kind}"))),
                Track::file(2, fixture(&format!("b.{kind}"))),
            ];
            let sound = rig.play_all(&tracks);
            assert_eq!(sound.len(), whole.len(), "{kind}");
            let off = worst(&sound, &whole);
            assert!(off <= tolerance, "{kind}: off by {off}");
            assert_eq!(
                rig.events,
                [Event::Started(1), Event::Started(2), Event::Finished]
            );
        }
    }

    #[test]
    fn split_files_join_without_a_gap_when_resampled() {
        let mut whole = Rig::new(48_000);
        let whole = whole.play_all(&[Track::file(1, fixture("full.flac"))]);
        assert_eq!(whole.len(), 3 * 48_000 * 2);
        let tracks = [
            Track::file(1, fixture("a.flac")),
            Track::file(2, fixture("b.flac")),
        ];
        assert_same(&Rig::new(48_000).play_all(&tracks), &whole, "a + b");
    }

    #[test]
    fn cue_tracks_add_up_to_the_file() {
        // The last piece has no end, like the last track of a cue sheet.
        for name in ["full.flac", "full.mp3", "full.ogg", "full.wav", "full.m4a"] {
            let tracks = [
                part(1, name, 0, Some(31)),
                part(2, name, 31, Some(100)),
                part(3, name, 100, Some(177)),
                part(4, name, 177, None),
            ];
            assert_same(&Rig::new(44_100).play_all(&tracks), &decoded(name), name);
        }
    }

    #[test]
    fn a_cue_track_played_alone_starts_and_ends_exactly() {
        let whole = decoded("full.flac");
        let sound = Rig::new(44_100).play_all(&[part(1, "full.flac", 31, Some(100))]);
        // 588 samples in a CD frame.
        assert_same(&sound, &whole[31 * 588 * 2..100 * 588 * 2], "part");
    }

    #[test]
    fn status_of_a_cue_track_is_relative_to_it() {
        let rig = Rig::new(44_100);
        rig.player.load_paused(
            part(7, "full.flac", 75, Some(150)),
            Duration::from_millis(400),
        );
        let status = rig.wait(|s| s.state == PlayState::Paused);
        assert_eq!(status.track, Some(7));
        assert_eq!(status.duration, Some(Duration::from_secs(1)));
        assert_eq!(status.position, Duration::from_millis(400));
    }

    #[test]
    fn seek_goes_to_the_exact_frame() {
        let whole = decoded("full.flac");
        let mut rig = Rig::new(44_100);
        rig.player
            .load_paused(Track::file(1, fixture("full.flac")), Duration::ZERO);
        rig.wait(|s| s.state == PlayState::Paused);
        rig.player.seek(Duration::from_secs(2));
        rig.wait(|s| s.position == Duration::from_secs(2));
        rig.player.resume();
        let sound = rig.pull_until(|_, events| events.contains(&Event::Finished));
        // Without the frames of silence and the fade at the beginning.
        let tail = 40_000 * 2;
        assert_same(
            &sound[sound.len() - tail..],
            &whole[whole.len() - tail..],
            "tail",
        );
        let start = sound.iter().position(|&s| s != 0.0).unwrap() / 2;
        let heard = sound.len() / 2 - start;
        assert!(heard.abs_diff(44_100) <= 4, "{heard}");
    }

    #[test]
    fn next_can_change_after_it_was_queued() {
        let mut rig = Rig::new(44_100);
        // Less than a second, so the next track is decoded right away.
        rig.player.play(part(1, "full.flac", 0, Some(30)));
        rig.player.set_next(Some(Track::file(2, fixture("a.flac"))));
        std::thread::sleep(Duration::from_millis(200));
        rig.player.set_next(Some(part(3, "b.flac", 0, Some(30))));
        rig.pull_until(|_, events| events.contains(&Event::Finished));
        assert_eq!(
            rig.events,
            [Event::Started(1), Event::Started(3), Event::Finished]
        );
    }

    #[test]
    fn seeking_back_keeps_the_queued_next_track() {
        let mut rig = Rig::new(44_100);
        rig.player.play(part(1, "full.flac", 0, Some(30)));
        rig.player
            .set_next(Some(part(2, "full.flac", 100, Some(120))));
        std::thread::sleep(Duration::from_millis(200));
        rig.player.seek(Duration::from_millis(100));
        rig.pull_until(|_, events| events.contains(&Event::Finished));
        assert_eq!(
            rig.events,
            [Event::Started(1), Event::Started(2), Event::Finished]
        );
    }

    #[test]
    fn bad_files_are_reported() {
        let mut rig = Rig::new(44_100);
        rig.player.play(Track::file(1, "/does/not/exist.flac"));
        rig.pull_until(|_, events| matches!(events, [Event::CannotPlay(1, _)]));
        rig.sync();
        assert_eq!(rig.player.status().state, PlayState::Stopped);
        // As a next track: the current one still plays to its end.
        rig.events.clear();
        rig.player.play(Track::file(2, fixture("a.flac")));
        rig.player
            .set_next(Some(Track::file(3, env!("CARGO_MANIFEST_PATH"))));
        let sound = rig.pull_until(|_, events| events.contains(&Event::Finished));
        assert_eq!(sound.len(), 61_234 * 2);
        assert!(
            rig.events
                .iter()
                .any(|e| matches!(e, Event::TrackError(3, _)))
        );
    }

    #[test]
    fn a_lost_output_is_opened_again_at_the_same_place() {
        let mut rig = Rig::new(44_100);
        rig.player.play(Track::file(1, fixture("full.flac")));
        rig.pull_until(|sound, _| sound.len() > 44_100);
        // The new device has another rate.
        let lost = {
            let mut output = rig.output.lock().unwrap();
            output.rate = 48_000;
            output.lost.take().unwrap()
        };
        lost();
        while rig.output.lock().unwrap().openings < 2 {
            std::thread::sleep(Duration::from_millis(1));
        }
        rig.sync();
        let position = rig.player.status().position;
        assert!(position >= Duration::from_millis(490), "{position:?}");
        rig.pull_until(|_, events| events.contains(&Event::Finished));
        assert_eq!(rig.events, [Event::Started(1), Event::Finished]);
    }

    #[test]
    fn without_an_output_the_player_says_so() {
        let mut rig = Rig::new(44_100);
        rig.output.lock().unwrap().broken = true;
        rig.player.play(Track::file(1, fixture("full.flac")));
        rig.pull_until(|_, events| matches!(events, [Event::OutputError(_), ..]));
        assert_ne!(rig.player.status().state, PlayState::Playing);
        rig.output.lock().unwrap().broken = false;
        rig.player.play(Track::file(1, fixture("full.flac")));
        rig.pull_until(|_, events| events.contains(&Event::Started(1)));
    }

    #[test]
    fn the_output_is_closed_when_idle_and_nothing_is_lost() {
        let whole = decoded("full.flac");
        let mut rig = Rig::new(44_100);
        rig.player
            .load_paused(Track::file(1, fixture("full.flac")), Duration::ZERO);
        rig.wait(|s| s.state == PlayState::Paused);
        while rig.output.lock().unwrap().renderer.is_some() {
            std::thread::sleep(Duration::from_millis(10));
        }
        rig.player.resume();
        let sound = rig.pull_until(|_, events| events.contains(&Event::Finished));
        assert_same(&sound, &whole, "resumed");
    }

    #[test]
    fn time_and_frames_convert_back() {
        for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
            for frame in [0, 1, 588, 12_345, 987_654_321] {
                assert_eq!(to_frames(to_time(frame, rate), rate), frame);
            }
        }
        assert_eq!(cd_to_frames(75, 44_100), 44_100);
        assert_eq!(cd_to_frames(1, 48_000), 640);
    }

    /// A WAV file that is deleted at the end of the test.
    pub(crate) struct Wav(pub PathBuf, pub Vec<i32>);

    impl Wav {
        /// Noise, so that every wrong bit shows.
        pub(crate) fn noise(name: &str, rate: u32, bits: u16, frames: usize) -> Self {
            let mut seed = 0x2545_f491_4f6c_dd1du64;
            let samples: Vec<i32> = (0..frames * 2)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed as i32) >> (32 - bits)
                })
                .collect();
            let size = usize::from(bits / 8);
            let data: Vec<u8> = samples
                .iter()
                .flat_map(|s| s.to_le_bytes().into_iter().take(size))
                .collect();
            let frame = 2 * u32::from(bits / 8);
            let mut file = b"RIFF".to_vec();
            file.extend((36 + data.len() as u32).to_le_bytes());
            file.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
            file.extend(rate.to_le_bytes());
            file.extend((rate * frame).to_le_bytes());
            file.extend((frame as u16).to_le_bytes());
            file.extend(bits.to_le_bytes());
            file.extend(b"data");
            file.extend((data.len() as u32).to_le_bytes());
            file.extend(data);
            let name = format!("rustbeef-{name}-{}.wav", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, file).unwrap();
            Self(path, samples)
        }

        fn sound(&self, bits: u32) -> Vec<f32> {
            let full = (1u32 << (bits - 1)) as f32;
            self.1.iter().map(|&s| s as f32 / full).collect()
        }
    }

    impl Drop for Wav {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn each_file_gets_its_own_rate_from_an_output_that_can() {
        let hires = Wav::noise("rates", 96_000, 24, 50_000);
        let mut rig = Rig::new(48_000);
        rig.output.lock().unwrap().follows = true;
        let tracks = [
            Track::file(1, fixture("a.flac")),
            Track::file(2, fixture("b.flac")),
            Track::file(3, &hires.0),
            Track::file(4, fixture("a.flac")),
        ];
        let sound = rig.play_all(&tracks);
        let a = decoded("a.flac");
        let want = [a.clone(), decoded("b.flac"), hires.sound(24), a].concat();
        assert_same(&sound, &want, "all four");
        let started = (1..=4).map(Event::Started);
        assert_eq!(
            rig.events,
            started.chain([Event::Finished]).collect::<Vec<_>>()
        );
        // a and b share one.
        assert_eq!(rig.output.lock().unwrap().openings, 3);
    }

    #[test]
    fn the_next_track_can_change_while_waiting_for_another_rate() {
        let hires = Wav::noise("change", 96_000, 24, 5_000);
        let mut rig = Rig::new(48_000);
        rig.output.lock().unwrap().follows = true;
        // Short, so that the end is reached at once.
        rig.player.play(part(1, "full.flac", 0, Some(30)));
        rig.player.set_next(Some(Track::file(2, &hires.0)));
        std::thread::sleep(Duration::from_millis(100));
        rig.player.set_next(Some(part(3, "b.flac", 0, Some(30))));
        rig.pull_until(|_, events| events.contains(&Event::Finished));
        let want = [Event::Started(1), Event::Started(3), Event::Finished];
        assert_eq!(rig.events, want);
        assert_eq!(rig.output.lock().unwrap().openings, 1);
    }

    #[test]
    fn another_device_goes_on_at_the_same_place() {
        let mut rig = Rig::new(48_000);
        rig.player.play(Track::file(1, fixture("full.flac")));
        rig.pull_until(|sound, _| sound.len() > 96_000);
        let signal = rig.player.status().signal.unwrap();
        assert_eq!((signal.source_rate, signal.output_rate), (44_100, 48_000));
        assert!(signal.converted() && !signal.bit_perfect());

        rig.player.set_device(Some("other".into()), 1.0);
        rig.sync();
        let status = rig.player.status();
        let position = status.position;
        assert!(
            position.abs_diff(Duration::from_secs(1)) < Duration::from_millis(20),
            "{position:?}"
        );
        assert_eq!(status.signal.unwrap().output_rate, 44_100);
        assert!(status.signal.unwrap().bit_perfect());
        rig.player.set_volume(0.5);
        rig.sync();
        assert!(!rig.player.status().signal.unwrap().bit_perfect());
        rig.pull_until(|_, events| events.contains(&Event::Finished));
        assert_eq!(rig.events, [Event::Started(1), Event::Finished]);
    }

    #[test]
    fn a_paused_track_does_not_take_the_output() {
        let rig = Rig::new(44_100);
        let track = Track::file(1, fixture("full.flac"));
        rig.player.load_paused(track, Duration::from_secs(1));
        rig.sync();
        rig.player.set_device(Some("other".into()), 1.0);
        rig.sync();
        assert_eq!(rig.output.lock().unwrap().openings, 0);
        assert_eq!(rig.player.status().position, Duration::from_secs(1));
        rig.player.resume();
        rig.sync();
        assert_eq!(rig.output.lock().unwrap().openings, 1);
    }

    #[test]
    fn replay_gain_and_headroom() {
        let whole = decoded("a.flac");
        let loudest = |sound: &[f32]| sound.iter().fold(0f32, |max, s| max.max(s.abs()));
        let play = |rate, mode, replay_gain| {
            let mut rig = Rig::new(rate);
            rig.player.set_replay_gain(mode);
            let mut track = Track::file(1, fixture("gain.flac"));
            track.replay_gain = replay_gain;
            loudest(&rig.play_all(&[track])) / loudest(&whole)
        };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.005, "{a}, not {b}");
        let none = ReplayGain::default();
        assert_eq!(play(44_100, ReplayGainMode::Off, none), 1.0);
        near(play(44_100, ReplayGainMode::Track, none), 0.5);
        // +3 dB, but the peak only allows 1 / 0.9.
        near(play(44_100, ReplayGainMode::Album, none), 1.0 / 0.9);
        // A cue sheet knows better.
        let sheet = ReplayGain {
            track_gain: Some(-12.04),
            ..none
        };
        near(play(44_100, ReplayGainMode::Track, sheet), 0.25);
        // Converted: 1 dB lower, unless it is lower already.
        near(play(48_000, ReplayGainMode::Off, none), HEADROOM);
        near(play(48_000, ReplayGainMode::Track, none), 0.5);
    }
}

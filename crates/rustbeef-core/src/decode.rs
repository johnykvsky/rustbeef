//! Decodes one audio file to interleaved stereo `f32`, with sample-exact seeking.

use std::fs::File;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use symphonia::core::audio::{Channels, GenericAudioBufferRef, Position};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_ALAC, CODEC_ID_MP3, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use crate::ReplayGain;
use crate::mp4;
use crate::tags::{self, Tags};
use crate::{Error, Result};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioInfo {
    /// Short name, e.g. "FLAC".
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Only for lossless formats.
    pub bits: Option<u32>,
    /// Length in frames. An estimate for MP3 files without a length header.
    pub frames: Option<u64>,
    /// Average over the whole file.
    pub kbps: Option<u32>,
}

pub struct Decoder {
    path: PathBuf,
    info: AudioInfo,
    format: Box<dyn FormatReader>,
    codec: Box<dyn AudioDecoder>,
    track_id: u32,
    /// Timestamp of frame 0.
    zero_ts: i64,
    delay: u32,
    /// The codec does not cut off what is before frame 0 and behind the end, so we do.
    cut: bool,
    /// Frames to decode before a seek target until the codec's output is right again.
    preroll: u64,
    /// The last decoded block (stereo), the frame it starts at and how much of it was read.
    block: Vec<f32>,
    block_start: u64,
    cursor: usize,
    raw: Vec<f32>,
    decoded_any: bool,
    /// Not to be read any further.
    ended: bool,
    last_error: Option<String>,
    replay_gain: Option<ReplayGain>,
}

struct Opened {
    format: Box<dyn FormatReader>,
    codec: Box<dyn AudioDecoder>,
    track: Track,
}

fn open(path: &Path) -> Result<Opened> {
    let file = File::open(path)?;
    if file.metadata()?.is_dir() {
        return Err(Error::Unsupported);
    }
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(convert)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(Error::Unsupported)?
        .clone();
    let codec = make_codec(&track)?;
    Ok(Opened {
        format,
        codec,
        track,
    })
}

fn make_codec(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(Error::Unsupported)?;
    // Without a LAME header symphonia only guesses the length of an MP3, and would cut off
    // whatever is beyond its guess.
    let exact = params.codec != CODEC_ID_MP3 || track.delay.is_some() || track.padding.is_some();
    symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default().gapless(exact))
        .map_err(convert)
}

/// The timestamp of the first frame that is meant to be heard.
fn zero_ts(track: &Track) -> i64 {
    let codec = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .map(|p| p.codec);
    // The start of an Ogg stream includes the encoder delay, that of an MP3 does not.
    let delay = if codec == Some(CODEC_ID_VORBIS) {
        track.delay.unwrap_or(0)
    } else {
        0
    };
    track.start_ts.get().saturating_add(i64::from(delay))
}

fn convert(e: SymError) -> Error {
    match e {
        SymError::IoError(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => Error::Io(e),
        SymError::Unsupported(_) | SymError::IoError(_) => Error::Unsupported,
        e => Error::Damaged(e.to_string()),
    }
}

impl Decoder {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        let Opened {
            format,
            codec,
            track,
        } = open(&path)?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or(Error::Unsupported)?;
        let sample_rate = params
            .sample_rate
            .filter(|&r| r > 0)
            .ok_or(Error::Unsupported)?;
        let codec_name = match codec.codec_info().short_name {
            name if name.starts_with("pcm") => "PCM".to_owned(),
            "vorbis" => "Vorbis".to_owned(),
            name => name.to_uppercase(),
        };
        let lossy = [CODEC_ID_AAC, CODEC_ID_MP3, CODEC_ID_VORBIS].contains(&params.codec);
        let bits = match (params.codec, params.extra_data.as_deref()) {
            // symphonia does not hand it out: the sixth byte of the setup data.
            (CODEC_ID_ALAC, Some(&[_, _, _, _, _, bits, ..])) => Some(u32::from(bits)),
            _ => params.bits_per_sample,
        };
        let trim = (params.codec == CODEC_ID_AAC)
            .then(|| mp4::trim(&path, sample_rate))
            .flatten();
        let frames = trim.map(|trim| trim.frames).or(track.num_frames);
        let delay = trim.map_or(track.delay.unwrap_or(0), |trim| trim.delay);
        let size = std::fs::metadata(&path)?.len();
        let kbps = frames
            .filter(|&f| f > 0)
            .map(|f| (size as f64 * 8.0 * f64::from(sample_rate) / f as f64 / 1000.0) as u32);
        let info = AudioInfo {
            codec: codec_name,
            sample_rate,
            channels: params.channels.as_ref().map_or(2, |c| c.count() as u16),
            bits: if lossy { None } else { bits },
            frames,
            kbps,
        };
        let preroll = match params.codec {
            CODEC_ID_AAC => 2 * 1024,
            CODEC_ID_MP3 => 10 * 1152,
            CODEC_ID_VORBIS => 2 * 8192,
            _ => 0,
        };
        Ok(Self {
            path,
            info,
            format,
            codec,
            track_id: track.id,
            zero_ts: zero_ts(&track) + trim.map_or(0, |trim| i64::from(trim.delay)),
            delay,
            cut: trim.is_some(),
            preroll,
            block: Vec::new(),
            block_start: 0,
            cursor: 0,
            raw: Vec::new(),
            decoded_any: false,
            ended: false,
            last_error: None,
            replay_gain: None,
        })
    }

    pub fn info(&self) -> &AudioInfo {
        &self.info
    }

    pub fn tags(&mut self) -> Tags {
        tags::read(self.format.as_mut(), &self.path)
    }

    /// From the tags. They are only read once.
    pub fn replay_gain(&mut self) -> ReplayGain {
        let gain = self.replay_gain.unwrap_or_else(|| self.tags().replay_gain);
        self.replay_gain = Some(gain);
        gain
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The frame that `read` returns next.
    pub fn position(&self) -> u64 {
        self.block_start + self.cursor as u64
    }

    /// Appends up to `max` stereo frames to `out`. Returns 0 only at the end of the file.
    pub fn read(&mut self, out: &mut Vec<f32>, max: usize) -> Result<usize> {
        if max == 0 || (self.available() == 0 && !self.decode_block()?) {
            return Ok(0);
        }
        let n = self.available().min(max);
        out.extend_from_slice(&self.block[self.cursor * 2..(self.cursor + n) * 2]);
        self.cursor += n;
        Ok(n)
    }

    /// Continues reading at exactly this frame.
    pub fn seek(&mut self, frame: u64) -> Result<()> {
        if frame == self.position() {
            return Ok(());
        }
        if frame >= self.block_start && frame < self.block_end() {
            self.cursor = (frame - self.block_start) as usize;
            return Ok(());
        }
        if self.jump(frame).is_ok_and(|there| there) {
            return Ok(());
        }
        // Some formats cannot go on after an error or the end of the file.
        self.reopen()?;
        if self.jump(frame).is_ok_and(|there| there) {
            return Ok(());
        }
        // Not seekable, or past the target: start over and decode up to it.
        self.reopen()?;
        self.skip_to(frame)?;
        Ok(())
    }

    /// False if the file cannot do it.
    fn jump(&mut self, frame: u64) -> Result<bool> {
        let from = frame.saturating_sub(self.preroll);
        // The encoder delay sits before frame 0, and has to be decoded too.
        let ts = if from == 0 {
            -i64::from(self.delay)
        } else {
            from as i64
        };
        let to = SeekTo::Timestamp {
            ts: Timestamp::new(self.zero_ts.saturating_add(ts)),
            track_id: self.track_id,
        };
        let sought = self.format.seek(SeekMode::Accurate, to).is_ok();
        self.codec.reset();
        self.clear(from);
        self.ended = false;
        Ok(sought && self.skip_to(frame)?)
    }

    fn reopen(&mut self) -> Result<()> {
        let Opened {
            format,
            codec,
            track,
        } = open(&self.path)?;
        (self.format, self.codec, self.track_id) = (format, codec, track.id);
        self.zero_ts = zero_ts(&track) + if self.cut { i64::from(self.delay) } else { 0 };
        self.clear(0);
        self.ended = false;
        Ok(())
    }

    fn clear(&mut self, position: u64) {
        self.block.clear();
        self.block_start = position;
        self.cursor = 0;
    }

    fn available(&self) -> usize {
        self.block.len() / 2 - self.cursor
    }

    fn block_end(&self) -> u64 {
        self.block_start + self.block.len() as u64 / 2
    }

    /// Decodes until the current block contains `frame`. False if that is already behind us.
    fn skip_to(&mut self, frame: u64) -> Result<bool> {
        while self.decode_block()? {
            if self.block_start > frame {
                return Ok(false);
            }
            if frame < self.block_end() {
                self.cursor = (frame - self.block_start) as usize;
                return Ok(true);
            }
        }
        Ok(true)
    }

    /// Replaces the current block. False at the end of the file.
    fn decode_block(&mut self) -> Result<bool> {
        self.clear(self.block_end());
        if self.ended {
            return Ok(false);
        }
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return self.end(),
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return self.end();
                }
                // Another Ogg stream follows in the same file.
                Err(SymError::ResetRequired) => {
                    if !self.next_chained_stream()? {
                        return self.end();
                    }
                    continue;
                }
                Err(e) => return Err(convert(e)),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.codec.decode(&packet) {
                Ok(audio) if audio.frames() == 0 => {}
                Ok(audio) => {
                    to_stereo(&audio, &mut self.raw, &mut self.block);
                    let ts = packet.pts.get().saturating_sub(self.zero_ts);
                    self.block_start = ts.max(0) as u64;
                    self.decoded_any = true;
                    if self.cut && !self.cut_block(ts) {
                        continue;
                    }
                    return Ok(true);
                }
                // Skip broken packets, like every other player.
                Err(SymError::DecodeError(e)) => self.last_error = Some(e.to_owned()),
                Err(SymError::IoError(e)) => self.last_error = Some(e.to_string()),
                Err(e) => return Err(convert(e)),
            }
        }
    }

    /// Leaves only what is meant to be heard of a block that starts at `ts`. False if that is
    /// nothing.
    fn cut_block(&mut self, ts: i64) -> bool {
        let before = usize::try_from(-ts.min(0)).unwrap_or(usize::MAX);
        let before = before.saturating_mul(2).min(self.block.len());
        self.block.drain(..before);
        let left = self.info.frames.unwrap_or(u64::MAX);
        let left = left.saturating_sub(self.block_start).saturating_mul(2);
        self.block
            .truncate(usize::try_from(left).unwrap_or(usize::MAX));
        !self.block.is_empty()
    }

    fn end(&mut self) -> Result<bool> {
        self.ended = true;
        match self.last_error.take() {
            Some(e) if !self.decoded_any => Err(Error::Damaged(e)),
            _ => Ok(false),
        }
    }

    fn next_chained_stream(&mut self) -> Result<bool> {
        let Some(track) = self.format.default_track(TrackType::Audio).cloned() else {
            return Ok(false);
        };
        let rate = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .and_then(|p| p.sample_rate);
        if rate != Some(self.info.sample_rate) {
            return Ok(false);
        }
        self.codec = make_codec(&track)?;
        self.track_id = track.id;
        // Its timestamps start over; ours go on.
        self.zero_ts = zero_ts(&track).saturating_sub(self.block_start as i64);
        Ok(true)
    }
}

fn to_stereo(audio: &GenericAudioBufferRef<'_>, raw: &mut Vec<f32>, out: &mut Vec<f32>) {
    let count = audio.num_planes();
    if count == 2 {
        audio.copy_to_vec_interleaved(out);
        return;
    }
    audio.copy_to_vec_interleaved(raw);
    out.clear();
    if count == 1 {
        out.extend(raw.iter().flat_map(|&s| [s, s]));
        return;
    }
    let gains = mix_gains(audio.spec().channels(), count);
    out.extend(raw.chunks_exact(count).flat_map(|frame| {
        frame
            .iter()
            .zip(&gains)
            .fold([0.0f32; 2], |[l, r], (s, g)| [l + s * g[0], r + s * g[1]])
    }));
}

/// How much of each channel goes to the left and to the right.
fn mix_gains(channels: &Channels, count: usize) -> Vec<[f32; 2]> {
    const HALF_POWER: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let mut gains = vec![[0.0, 0.0]; count];
    match channels {
        Channels::Positioned(positions) => {
            let left = Position::FRONT_LEFT | Position::FRONT_LEFT_CENTER;
            let right = Position::FRONT_RIGHT | Position::FRONT_RIGHT_CENTER;
            let rear_left = Position::REAR_LEFT | Position::SIDE_LEFT;
            let rear_right = Position::REAR_RIGHT | Position::SIDE_RIGHT;
            let middle = Position::FRONT_CENTER | Position::REAR_CENTER;
            for (gain, position) in gains.iter_mut().zip(positions.iter()) {
                *gain = if left.contains(position) {
                    [1.0, 0.0]
                } else if right.contains(position) {
                    [0.0, 1.0]
                } else if rear_left.contains(position) {
                    [HALF_POWER, 0.0]
                } else if rear_right.contains(position) {
                    [0.0, HALF_POWER]
                } else if middle.contains(position) {
                    [HALF_POWER, HALF_POWER]
                } else {
                    [0.0, 0.0]
                };
            }
        }
        _ => {
            gains[0] = [1.0, 0.0];
            gains[1] = [0.0, 1.0];
        }
    }
    // Keep the sum of all channels from clipping.
    let peak = |side: usize| gains.iter().map(|g| g[side]).sum::<f32>();
    let scale = 1.0 / peak(0).max(peak(1)).max(1.0);
    gains.iter().map(|g| [g[0] * scale, g[1] * scale]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surround_is_mixed_without_clipping() {
        let five_one = Position::FRONT_LEFT
            | Position::FRONT_RIGHT
            | Position::FRONT_CENTER
            | Position::LFE1
            | Position::REAR_LEFT
            | Position::REAR_RIGHT;
        let gains = mix_gains(&Channels::Positioned(five_one), 6);
        for side in 0..2 {
            let sum: f32 = gains.iter().map(|g| g[side]).sum();
            assert!((sum - 1.0).abs() < 1e-6);
        }
        assert_eq!(gains[0][1], 0.0);
        assert_eq!(gains[2][0], gains[2][1]);
        assert_eq!(gains[3], [0.0, 0.0]);
    }
}

//! Where the sound goes: to the sound server of the desktop, through cpal, or directly to a device.

use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig};

use crate::direct::{Direct, Reservation};
use crate::dither::Dither;
use crate::render::SharedRenderer;
use crate::{Error, Result};

/// Where the engine sends its sound. Lives on the engine's thread.
pub trait Output {
    /// Starts pulling from the renderer, at a rate that suits a file with `source_rate`. `lost`
    /// is called when the device goes away and the output has to be opened again.
    fn open(
        &mut self,
        source_rate: u32,
        renderer: SharedRenderer,
        lost: Box<dyn Fn() + Send>,
    ) -> Result<Opened>;
    /// The rate that `open` would choose. Only asked while it is open.
    fn rate_for(&self, source_rate: u32) -> u32;
    /// Another device, to be opened directly, or None for the sound server. Only while closed.
    fn select(&mut self, device: Option<String>);
    fn close(&mut self);
    /// Like `close`, but it is opened again at once.
    fn close_for_now(&mut self) {
        self.close();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Opened {
    pub rate: u32,
    /// None: floating point.
    pub bits: Option<u32>,
    /// Straight to the device, not through a sound server.
    pub exclusive: bool,
    /// From the renderer to the ear, at most.
    pub latency: Duration,
}

/// Takes the sound as fast as a sound card would, and throws it away.
#[cfg(feature = "silent")]
#[derive(Default)]
pub struct Silence {
    /// Dropping it ends the thread.
    running: Option<std::sync::mpsc::Sender<()>>,
    device: Option<String>,
}

#[cfg(feature = "silent")]
impl Output for Silence {
    fn open(
        &mut self,
        source_rate: u32,
        renderer: SharedRenderer,
        _lost: Box<dyn Fn() + Send>,
    ) -> Result<Opened> {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let rate = self.rate_for(source_rate);
        renderer.lock().unwrap().set_rate(rate);
        let (running, ended) = channel::<()>();
        self.running = Some(running);
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let mut done = 0;
            let mut block = [0.0; 960];
            while ended.recv_timeout(std::time::Duration::from_millis(5))
                == Err(RecvTimeoutError::Timeout)
            {
                let due = start.elapsed().as_millis() as u64 * u64::from(rate) / 1000;
                while done + 480 <= due {
                    renderer.lock().unwrap().render(&mut block);
                    done += 480;
                }
            }
        });
        Ok(Opened {
            rate,
            bits: self.device.as_ref().map(|_| 32),
            exclusive: self.device.is_some(),
            latency: Duration::ZERO,
        })
    }

    fn rate_for(&self, source_rate: u32) -> u32 {
        if self.device.is_some() {
            source_rate
        } else {
            48_000
        }
    }

    fn select(&mut self, device: Option<String>) {
        self.device = device;
    }

    fn close(&mut self) {
        self.running = None;
    }
}

#[derive(Default)]
pub struct SoundCard {
    stream: Option<cpal::Stream>,
    /// What the sound server runs at without being asked, and what it would switch to.
    default_rate: u32,
    allowed_rates: Vec<u32>,
    /// Opened directly instead.
    device: Option<String>,
    direct: Option<Direct>,
    /// Kept from the last time it was open.
    reservation: Option<Reservation>,
}

impl Output for SoundCard {
    fn open(
        &mut self,
        source_rate: u32,
        renderer: SharedRenderer,
        lost: Box<dyn Fn() + Send>,
    ) -> Result<Opened> {
        self.close_for_now();
        let reservation = self.reservation.take();
        if let Some(id) = &self.device {
            let (direct, opened) = Direct::open(id, reservation, source_rate, renderer, lost)?;
            self.direct = Some(direct);
            return Ok(opened);
        }
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| Error::Output("no device found".into()))?;
        let default = device.default_output_config().map_err(fail)?;
        self.default_rate = default.sample_rate();
        self.allowed_rates = pipewire_rates();
        let config = StreamConfig {
            channels: default.channels(),
            sample_rate: self.rate_for(source_rate),
            buffer_size: cpal::BufferSize::Default,
        };
        let stream = match default.sample_format() {
            SampleFormat::F32 => start::<f32>(&device, config, renderer, lost),
            SampleFormat::I16 => start::<i16>(&device, config, renderer, lost),
            SampleFormat::I24 => start::<cpal::I24>(&device, config, renderer, lost),
            SampleFormat::I32 => start::<i32>(&device, config, renderer, lost),
            SampleFormat::U8 => start::<u8>(&device, config, renderer, lost),
            SampleFormat::F64 => start::<f64>(&device, config, renderer, lost),
            other => Err(Error::Output(format!(
                "sample format {other} is not supported"
            ))),
        }?;
        self.stream = Some(stream);
        Ok(Opened {
            rate: config.sample_rate,
            bits: match default.sample_format() {
                SampleFormat::F32 | SampleFormat::F64 => None,
                other => Some(other.bits_per_sample()),
            },
            exclusive: false,
            // More than any sound server is known to need.
            latency: Duration::from_millis(150),
        })
    }

    fn rate_for(&self, source_rate: u32) -> u32 {
        match &self.direct {
            Some(direct) => direct.rate_for(source_rate),
            None if self.allowed_rates.contains(&source_rate) => source_rate,
            None => self.default_rate,
        }
    }

    fn select(&mut self, device: Option<String>) {
        self.device = device;
    }

    fn close(&mut self) {
        self.stream = None;
        self.direct = None;
        self.reservation = None;
    }

    fn close_for_now(&mut self) {
        self.stream = None;
        if let Some(direct) = self.direct.take() {
            self.reservation = direct.stop();
        }
    }
}

/// The rates that PipeWire may switch the device to. With any other, it would convert, and we
/// can do that better. Empty without PipeWire.
fn pipewire_rates() -> Vec<u32> {
    let child = std::process::Command::new("pw-metadata")
        .args(["-n", "settings"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Vec::new();
    };
    let start = Instant::now();
    while !matches!(child.try_wait(), Ok(Some(_))) {
        if start.elapsed() > Duration::from_millis(500) {
            let _ = child.kill();
            let _ = child.wait();
            return Vec::new();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let output = child.wait_with_output().map(|o| o.stdout);
    parse_rates(&String::from_utf8_lossy(&output.unwrap_or_default()))
}

/// "update: id:0 key:'clock.allowed-rates' value:'[ 44100 48000 ]' type:''"
fn parse_rates(text: &str) -> Vec<u32> {
    let values = |key: &str| -> Vec<u32> {
        let key = format!("key:'{key}' value:'");
        let value = text
            .lines()
            .find_map(|line| line.split_once(&key)?.1.split('\'').next());
        value
            .unwrap_or_default()
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse().ok())
            .filter(|&n| n > 0)
            .collect()
    };
    let forced = values("clock.force-rate");
    if forced.is_empty() {
        values("clock.allowed-rates")
    } else {
        forced
    }
}

fn fail(e: cpal::Error) -> Error {
    Error::Output(e.to_string())
}

fn start<T: SizedSample + FromSample<f32> + Send + 'static>(
    device: &cpal::Device,
    config: StreamConfig,
    renderer: SharedRenderer,
    lost: Box<dyn Fn() + Send>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels.max(1));
    if let Ok(mut renderer) = renderer.lock() {
        renderer.set_rate(config.sample_rate);
    }
    let mut stereo = Vec::new();
    let mut dither = Dither::default();
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                stereo.resize(data.len() / channels * 2, 0.0);
                match renderer.try_lock() {
                    Ok(mut renderer) => renderer.render(&mut stereo),
                    Err(_) => stereo.fill(0.0),
                }
                if T::FORMAT == SampleFormat::I16 {
                    dither.reduce(&mut stereo);
                }
                for (out, frame) in data
                    .chunks_exact_mut(channels)
                    .zip(stereo.as_chunks::<2>().0)
                {
                    if channels == 1 {
                        out[0] = T::from_sample((frame[0] + frame[1]) / 2.0);
                        continue;
                    }
                    out.fill(T::EQUILIBRIUM);
                    out[0] = T::from_sample(frame[0]);
                    out[1] = T::from_sample(frame[1]);
                }
            },
            move |e| match e.kind() {
                ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => {}
                _ => lost(),
            },
            None,
        )
        .map_err(fail)?;
    stream.play().map_err(fail)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_pipewire_may_switch_to() {
        let settings = |allowed: &str, forced: &str| {
            format!(
                "Found \"settings\" metadata 31\nupdate: id:0 key:'clock.rate' value:'48000' type:''\n\
                 update: id:0 key:'clock.allowed-rates' value:'{allowed}' type:''\n\
                 update: id:0 key:'clock.force-rate' value:'{forced}' type:''\n"
            )
        };
        assert_eq!(parse_rates(&settings("[ 48000 ]", "0")), [48_000]);
        let both = [44_100, 48_000];
        assert_eq!(parse_rates(&settings("[ 44100 48000 ]", "0")), both);
        assert_eq!(parse_rates(&settings("[ 44100, 48000 ]", "0")), both);
        assert_eq!(parse_rates(&settings("[ 44100 ]", "96000")), [96_000]);
        assert!(parse_rates("").is_empty());
    }
}

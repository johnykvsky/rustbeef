//! A sound device that is opened directly, past the sound server: at the rate of the file, with
//! nothing mixed in and nothing converted behind our back. Nobody else can use it meanwhile.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use zbus::block_on;
use zbus::connection::{Builder, Connection};
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};

use crate::dither::Dither;
use crate::output::Opened;
use crate::render::SharedRenderer;
use crate::{Error, Result};

/// Large, because nothing here is in a hurry and a gap would be heard.
const BUFFER: Duration = Duration::from_millis(200);
const PERIOD: Duration = Duration::from_millis(50);
/// The sound server needs a moment to let go of a device.
const PATIENCE: Duration = Duration::from_secs(2);

const EINTR: i32 = 4;
const EAGAIN: i32 = 11;
const EBUSY: i32 = 16;
const EPIPE: i32 = 32;
const ESTRPIPE: i32 = 86;

const RATES: [u32; 15] = [
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    352_800, 384_000, 705_600, 768_000,
];
/// The best first. More bits than the file has are filled with zeros, which changes nothing.
const FORMATS: [(Format, u32); 4] = [
    (Format::S32LE, 32),
    (Format::S243LE, 24),
    (Format::S24LE, 24),
    (Format::S16LE, 16),
];

/// A sound device that can be opened directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// The name ALSA knows it by, the same after a restart.
    pub id: String,
    pub name: String,
}

/// All devices that can play.
pub fn devices() -> Vec<Device> {
    let read = |name: &str| std::fs::read_to_string(format!("/proc/asound/{name}"));
    let (Ok(cards), Ok(pcm)) = (read("cards"), read("pcm")) else {
        return Vec::new();
    };
    parse_devices(&cards, &pcm)
}

fn parse_devices(cards: &str, pcm: &str) -> Vec<Device> {
    // " 1 [Generic        ]: HDA-Intel - HD-Audio Generic"
    let card = |wanted: u32| {
        cards.lines().find_map(|line| {
            let (number, rest) = line.split_once('[')?;
            let (id, rest) = rest.split_once(']')?;
            let name = rest.split_once(" - ").map_or(id, |(_, name)| name);
            (number.trim().parse() == Ok(wanted)).then(|| (id.trim(), name.trim()))
        })
    };
    // "01-00: ALC287 Analog : ALC287 Analog : playback 1 : capture 1"
    let device = |line: &str| {
        let (numbers, rest) = line.split_once(':')?;
        let (number, device) = numbers.split_once('-')?;
        let (id, name) = card(number.trim().parse().ok()?)?;
        let device: u32 = device.trim().parse().ok()?;
        let mut parts = rest.split(" : ").map(str::trim);
        let part = parts.next().unwrap_or_default();
        parts.any(|p| p.starts_with("playback")).then(|| Device {
            id: format!("hw:CARD={id},DEV={device}"),
            name: format!("{name}, {part}"),
        })
    };
    pcm.lines().filter_map(device).collect()
}

/// The rate that harms the sound least: its own, or else a multiple, or else the next above.
fn best_rate(rates: &[u32], source: u32) -> u32 {
    let least = |ok: &dyn Fn(u32) -> bool| rates.iter().copied().filter(|&r| ok(r)).min();
    least(&|r| r >= source && r.is_multiple_of(source))
        .or_else(|| least(&|r| r > source))
        .or_else(|| {
            rates
                .iter()
                .copied()
                .filter(|r| source.is_multiple_of(*r))
                .max()
        })
        .or_else(|| rates.iter().copied().max())
        .unwrap_or(source)
}

/// Settles the rate and the size of the buffer, as near to what we want as the device allows.
fn with_buffer<'a>(hw: &HwParams<'a>, rate: u32) -> Option<HwParams<'a>> {
    let buffer = |hw: &HwParams| {
        let time = BUFFER.as_micros() as u32;
        hw.set_buffer_time_near(time, ValueOr::Nearest).map(drop)
    };
    let period = |hw: &HwParams| {
        let time = PERIOD.as_micros() as u32;
        hw.set_period_time_near(time, ValueOr::Nearest).map(drop)
    };
    type Step<'s> = &'s dyn Fn(&HwParams) -> alsa::Result<()>;
    let ways: [&[Step]; 4] = [&[&period, &buffer], &[&buffer, &period], &[&buffer], &[]];
    ways.iter().find_map(|steps| {
        let hw = hw.clone();
        hw.set_rate(rate, ValueOr::Nearest).ok()?;
        steps.iter().try_for_each(|step| step(&hw)).ok()?;
        Some(hw)
    })
}

/// An open device. Closed when dropped.
pub struct Direct {
    rates: Vec<u32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Given back after the device is closed.
    reservation: Option<Reservation>,
}

impl Direct {
    /// `reservation`: of the same card, from [`Self::stop`].
    pub fn open(
        id: &str,
        reservation: Option<Reservation>,
        source_rate: u32,
        renderer: SharedRenderer,
        lost: Box<dyn Fn() + Send>,
    ) -> Result<(Self, Opened)> {
        Self::open_as(id, &FORMATS, reservation, source_rate, renderer, lost)
    }

    fn open_as(
        id: &str,
        formats: &[(Format, u32)],
        reservation: Option<Reservation>,
        source_rate: u32,
        renderer: SharedRenderer,
        lost: Box<dyn Fn() + Send>,
    ) -> Result<(Self, Opened)> {
        let reservation = match (reservation, card_number(id)) {
            (Some(kept), _) => Some(kept),
            (None, Some(card)) => Reservation::get(Builder::session(), card)?,
            (None, None) => None,
        };
        let pcm = open_pcm(id)?;
        let fail = |e: alsa::Error| Error::Output(format!("{id}: {e}"));

        let hw = HwParams::any(&pcm).map_err(fail)?;
        hw.set_rate_resample(false).map_err(fail)?;
        hw.set_access(Access::RWInterleaved).map_err(fail)?;
        let channels = match hw.set_channels(2) {
            Ok(()) => 2,
            Err(_) => hw.set_channels_near(2).map_err(fail)?,
        };
        let &(format, bits) = formats
            .iter()
            .find(|(format, _)| hw.test_format(*format).is_ok())
            .ok_or_else(|| Error::Output(format!("{id}: no known sample format")))?;
        hw.set_format(format).map_err(fail)?;
        let rates: Vec<u32> = RATES
            .into_iter()
            .chain([source_rate])
            .filter(|&rate| hw.test_rate(rate).is_ok())
            .collect();
        // Not every device can do all combinations that it claims to.
        let mut possible = rates;
        let (settled, rate) = loop {
            let rate = best_rate(&possible, source_rate);
            if let Some(hw) = with_buffer(&hw, rate) {
                break (hw, rate);
            }
            possible.retain(|&r| r != rate);
            if possible.is_empty() {
                return Err(Error::Output(format!("{id}: no usable sample rate")));
            }
        };
        let rates = possible;
        drop(hw);
        let hw = settled;
        pcm.hw_params(&hw).map_err(fail)?;
        let buffer = hw.get_buffer_size().map_err(fail)?;
        let period = hw.get_period_size().map_err(fail)?;
        drop(hw);
        let sw = pcm.sw_params_current().map_err(fail)?;
        sw.set_start_threshold(buffer).map_err(fail)?;
        sw.set_avail_min(period).map_err(fail)?;
        pcm.sw_params(&sw).map_err(fail)?;
        drop(sw);

        if let Ok(mut renderer) = renderer.lock() {
            renderer.set_rate(rate);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let writer = Writer {
            pcm,
            renderer,
            format,
            channels: channels as usize,
            period: period as usize,
            rate,
            stop: stop.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("sound card".into())
            .spawn(move || {
                if writer.run().is_err() {
                    lost();
                }
            })?;
        let opened = Opened {
            rate,
            bits: Some(bits),
            exclusive: true,
            latency: Duration::from_secs_f64(buffer as f64 / f64::from(rate)),
        };
        let this = Self {
            rates,
            stop,
            thread: Some(thread),
            reservation,
        };
        Ok((this, opened))
    }

    pub fn rate_for(&self, source_rate: u32) -> u32 {
        best_rate(&self.rates, source_rate)
    }
}

impl Direct {
    /// Closes the device, but keeps others from taking it before it is opened again.
    pub fn stop(mut self) -> Option<Reservation> {
        self.end();
        self.reservation.take()
    }

    fn end(&mut self) {
        self.stop.store(true, Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        self.end();
    }
}

fn open_pcm(id: &str) -> Result<PCM> {
    let name = std::ffi::CString::new(id).map_err(|_| Error::Output("bad device".into()))?;
    let start = Instant::now();
    loop {
        match PCM::open(&name, Direction::Playback, true) {
            Ok(pcm) => return Ok(pcm),
            Err(e) if e.errno().abs() == EBUSY => {
                if start.elapsed() >= PATIENCE {
                    return Err(Error::Output(format!("{id} is in use by another program")));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(Error::Output(format!("{id} cannot be opened: {e}"))),
        }
    }
}

struct Writer {
    pcm: PCM,
    renderer: SharedRenderer,
    format: Format,
    channels: usize,
    /// In frames.
    period: usize,
    rate: u32,
    stop: Arc<AtomicBool>,
}

impl Writer {
    /// Until told to stop, or until the device is gone.
    fn run(&self) -> alsa::Result<()> {
        let mut dither = Dither::default();
        let mut stereo = vec![0.0; self.period * 2];
        let mut bytes = Vec::new();
        while !self.stop.load(Acquire) {
            match self.renderer.lock() {
                Ok(mut renderer) => renderer.render(&mut stereo),
                Err(_) => stereo.fill(0.0),
            }
            if self.format == Format::S16LE {
                dither.reduce(&mut stereo);
            }
            bytes.clear();
            encode(&stereo, self.format, self.channels, &mut bytes);
            self.write(&bytes)?;
            if cfg!(test) {
                // The devices of the tests take everything at once.
                std::thread::sleep(Duration::from_secs_f64(
                    self.period as f64 / f64::from(self.rate),
                ));
            }
        }
        // At once. Whoever stops has let the sound fade out before.
        self.pcm.drop()
    }

    fn write(&self, bytes: &[u8]) -> alsa::Result<()> {
        let io = self.pcm.io_bytes();
        let frame = bytes.len() / self.period;
        let mut done = 0;
        while done < bytes.len() && !self.stop.load(Acquire) {
            let result = match io.writei(&bytes[done..]) {
                Ok(frames) => {
                    done += frames * frame;
                    Ok(())
                }
                Err(e) if e.errno().abs() == EAGAIN => self.pcm.wait(Some(100)).map(drop),
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                match e.errno().abs() {
                    // Too late, or the computer was asleep: go on.
                    EPIPE | ESTRPIPE | EINTR => self.pcm.try_recover(e, true)?,
                    _ => return Err(e),
                }
            }
        }
        Ok(())
    }
}

/// Channels after the second stay silent.
fn encode(stereo: &[f32], format: Format, channels: usize, out: &mut Vec<u8>) {
    // Whole numbers of up to 24 bit come back exactly as they were in the file.
    let whole = |s: f32, bits: u32| {
        let full = f64::from(1u32 << (bits - 1));
        (f64::from(s) * full).round().clamp(-full, full - 1.0) as i32
    };
    for frame in stereo.as_chunks::<2>().0 {
        for channel in 0..channels {
            let s = match (channel, channels) {
                (0, 1) => (frame[0] + frame[1]) / 2.0,
                (0 | 1, _) => frame[channel],
                _ => 0.0,
            };
            match format {
                Format::S16LE => out.extend((whole(s, 16) as i16).to_le_bytes()),
                Format::S243LE => out.extend(&whole(s, 24).to_le_bytes()[..3]),
                Format::S24LE => out.extend(whole(s, 24).to_le_bytes()),
                _ => out.extend(whole(s, 32).to_le_bytes()),
            }
        }
    }
}

/// "hw:CARD=Generic,DEV=0" is a card of the computer. Other names are not.
fn card_number(id: &str) -> Option<u32> {
    let card = id.strip_prefix("hw:CARD=")?.split(',').next()?;
    let link = std::fs::read_link(format!("/proc/asound/{card}")).ok()?;
    link.to_str()?.strip_prefix("card")?.parse().ok()
}

/// Sound servers and programs agree on who has a card by owning a name on the session bus.
/// PipeWire and PulseAudio let go of the card when asked, and take it back when the name is free.
pub struct Reservation {
    connection: Connection,
    name: String,
    since: Instant,
}

/// Answers others who want the card. WirePlumber asks right after giving it up, and does not
/// notice when the card is free again as long as it waits for the answer.
struct Holder {
    device: String,
}

#[zbus::interface(name = "org.freedesktop.ReserveDevice1")]
impl Holder {
    /// The music goes on.
    fn request_release(&self, _priority: i32) -> bool {
        false
    }

    #[zbus(property)]
    fn priority(&self) -> i32 {
        PRIORITY
    }

    #[zbus(property)]
    fn application_name(&self) -> &str {
        "rustbeef"
    }

    #[zbus(property)]
    fn application_device_name(&self) -> &str {
        &self.device
    }
}

/// Above the 0 of programs that do not care, and the -20 of the sound servers.
const PRIORITY: i32 = 10;

impl Reservation {
    /// None if there is nobody to agree with. An error if another program wants to keep it.
    fn get(builder: Builder<'_>, card: u32) -> Result<Option<Self>> {
        let name = format!("org.freedesktop.ReserveDevice1.Audio{card}");
        let path = format!("/org/freedesktop/ReserveDevice1/Audio{card}");
        let device = format!("hw:{card}");
        let builder = builder
            .method_timeout(PATIENCE)
            .serve_at(path.clone(), Holder { device });
        let Ok(connection) = block_on(builder.build()) else {
            return Ok(None);
        };
        // Get in line before asking, and never take the name by force. WirePlumber asks for it
        // again right after giving it up, but the bus serves us first. If it loses the name in
        // any other way, it does not take the card back later.
        let fail = |e: zbus::Error| Error::Output(e.to_string());
        let request = connection.request_name_with_flags(name.as_str(), RequestNameFlags::empty());
        if block_on(request).map_err(fail)? == RequestNameReply::InQueue {
            let reply = block_on(connection.call_method(
                Some(name.as_str()),
                path.as_str(),
                Some("org.freedesktop.ReserveDevice1"),
                "RequestRelease",
                &PRIORITY,
            ));
            let released = reply.ok().and_then(|r| r.body().deserialize::<bool>().ok());
            if released == Some(false) {
                return Err(Error::Output(
                    "another program needs the sound card for itself".into(),
                ));
            }
            let bus = block_on(DBusProxy::new(&connection)).map_err(fail)?;
            let is_ours = || {
                let owner = block_on(bus.get_name_owner(name.as_str().try_into().ok()?)).ok()?;
                Some(Some(owner.as_str()) == connection.unique_name().map(|n| n.as_str()))
            };
            let start = Instant::now();
            while is_ours() != Some(true) {
                if start.elapsed() >= PATIENCE {
                    // Opening the device will show whether it is free.
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(Some(Self {
            connection,
            name,
            since: Instant::now(),
        }))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // Others may just be finding out that we have it. If it was free again before they are
        // done with that, they could miss it.
        let settled = Duration::from_millis(500);
        std::thread::sleep(settled.saturating_sub(self.since.elapsed()));
        let _ = block_on(self.connection.release_name(self.name.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::*;
    use crate::player::tests::{Wav, fixture};
    use crate::{Decoder, Event, Player, ReplayGainMode, Track};

    #[test]
    fn lists_what_can_play() {
        let cards = " 0 [NVidia         ]: HDA-Intel - HDA NVidia\n                      HDA NVidia at 0xd1 irq 82\n \
             1 [Generic        ]: HDA-Intel - HD-Audio Generic\n                      HD-Audio Generic at 0xd2 irq 83\n";
        let pcm = "00-03: HDMI 0 : HDMI 0 : playback 1\n\
             01-00: ALC287 Analog : ALC287 Analog : playback 1 : capture 1\n\
             01-02: Mic : Mic : capture 1\n";
        let device = |id: &str, name: &str| Device {
            id: id.into(),
            name: name.into(),
        };
        assert_eq!(
            parse_devices(cards, pcm),
            [
                device("hw:CARD=NVidia,DEV=3", "HDA NVidia, HDMI 0"),
                device("hw:CARD=Generic,DEV=0", "HD-Audio Generic, ALC287 Analog"),
            ]
        );
        assert!(parse_devices("--- no soundcards ---", "").is_empty());
    }

    #[test]
    fn the_rate_that_harms_least() {
        let chip = [44_100, 48_000, 96_000, 192_000];
        for (source, want) in [
            (44_100, 44_100),
            (96_000, 96_000),
            (88_200, 96_000),
            (176_400, 192_000),
            (22_050, 44_100),
            (32_000, 96_000),
            (384_000, 192_000),
            (352_800, 44_100),
        ] {
            assert_eq!(best_rate(&chip, source), want, "{source}");
        }
        assert_eq!(best_rate(&[48_000], 44_100), 48_000);
        assert_eq!(best_rate(&[48_000], 192_000), 48_000);
    }

    #[test]
    fn numbers_come_out_as_they_were() {
        for bits in [16, 24] {
            let full = 1 << (bits - 1);
            let numbers: Vec<i32> = (-full..full)
                .step_by(if bits == 16 { 1 } else { 255 })
                .chain([full - 1, full - 1])
                .collect();
            let numbers = &numbers[..numbers.len() & !1];
            let sound: Vec<f32> = numbers.iter().map(|&n| n as f32 / full as f32).collect();
            let mut out = Vec::new();
            encode(&sound, Format::S32LE, 2, &mut out);
            let back = out
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| i32::from_le_bytes(*b));
            assert!(back.eq(numbers.iter().map(|n| n << (32 - bits))));
        }
        let mut out = Vec::new();
        encode(&[-1.0, 1.0], Format::S243LE, 4, &mut out);
        assert_eq!(out, [0, 0, 0x80, 0xff, 0xff, 0x7f, 0, 0, 0, 0, 0, 0]);
        out.clear();
        encode(&[0.5, 0.25], Format::S16LE, 1, &mut out);
        assert_eq!(out, 12_288i16.to_le_bytes());
    }

    /// An ALSA device that writes what a sound card would get into a file.
    struct Recorder(PathBuf);

    impl Recorder {
        fn new(name: &str) -> Self {
            let name = format!("rustbeef-{name}-{}.raw", std::process::id());
            Self(std::env::temp_dir().join(name))
        }

        fn id(&self) -> String {
            format!("file:FILE={},FORMAT=raw", self.0.display())
        }

        /// Without the silence before and after.
        fn sound(&self) -> Vec<i32> {
            let bytes = std::fs::read(&self.0).unwrap();
            let all: Vec<i32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| i32::from_le_bytes(*b))
                .collect();
            let first = all.iter().position(|&s| s != 0).unwrap();
            let last = all.iter().rposition(|&s| s != 0).unwrap();
            all[first..=last].to_vec()
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn trimmed(numbers: impl IntoIterator<Item = i32>) -> Vec<i32> {
        let all: Vec<i32> = numbers.into_iter().collect();
        let first = all.iter().position(|&s| s != 0).unwrap();
        let last = all.iter().rposition(|&s| s != 0).unwrap();
        all[first..=last].to_vec()
    }

    /// Plays through everything that is used for a real sound card.
    fn record(name: &str, tracks: &[Track]) -> Vec<i32> {
        let recorder = Recorder::new(name);
        let player = Player::new();
        player.set_device(Some(recorder.id()), 1.0);
        player.set_replay_gain(ReplayGainMode::Off);
        player.play(tracks[0].clone());
        player.set_next(tracks.get(1).cloned());
        let mut perfect = false;
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(20), "stuck");
            match player.events().recv_timeout(Duration::from_millis(20)) {
                Ok(Event::Finished) => break,
                Ok(Event::Started(_)) => {}
                Ok(other) => panic!("{other:?}"),
                Err(_) => perfect |= player.status().signal.is_some_and(|s| s.bit_perfect()),
            }
        }
        assert!(perfect);
        // The last period is still being written.
        std::thread::sleep(Duration::from_millis(150));
        drop(player);
        recorder.sound()
    }

    #[test]
    fn a_cd_reaches_the_device_bit_for_bit_and_without_a_gap() {
        let tracks = [
            Track::file(1, fixture("a.flac")),
            Track::file(2, fixture("b.flac")),
        ];
        let mut want = Vec::new();
        let mut whole = Decoder::open(fixture("full.wav")).unwrap();
        while whole.read(&mut want, 10_000).unwrap() > 0 {}
        let want = trimmed(want.iter().map(|s| ((s * 32_768.0) as i32) << 16));
        let got = record("cd", &tracks);
        assert!(got == want, "{} samples, not {}", got.len(), want.len());
    }

    #[test]
    fn hires_reaches_the_device_bit_for_bit() {
        for (rate, bits) in [(96_000, 24), (192_000, 24), (44_100, 16)] {
            let wav = Wav::noise(&format!("hires{rate}"), rate, bits, rate as usize / 2);
            let got = record(&format!("hires{rate}"), &[Track::file(1, &wav.0)]);
            let want = trimmed(wav.1.iter().map(|s| s << (32 - bits)));
            assert!(
                got == want,
                "{rate}: {} samples, not {}",
                got.len(),
                want.len()
            );
        }
    }

    #[test]
    fn a_missing_device_is_an_error_and_no_other_is_used() {
        let player = Player::new();
        player.set_device(Some("hw:CARD=NoSuchCard,DEV=0".into()), 1.0);
        player.play(Track::file(1, fixture("a.flac")));
        let event = player
            .events()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert!(matches!(event, Event::OutputError(_)), "{event:?}");
        player.sync();
        assert_eq!(player.status().state, crate::PlayState::Paused);
        assert_eq!(player.status().signal, None);
    }

    /// Stands in for PipeWire.
    struct Owner {
        gives: bool,
    }

    #[zbus::interface(name = "org.freedesktop.ReserveDevice1")]
    impl Owner {
        async fn request_release(
            &self,
            priority: i32,
            #[zbus(connection)] connection: &Connection,
        ) -> bool {
            assert!(priority > 0);
            if self.gives {
                let _ = connection.release_name(NAME).await;
            }
            self.gives
        }
    }

    const NAME: &str = "org.freedesktop.ReserveDevice1.Audio7";

    /// Also ends when a test fails.
    struct Daemon(std::process::Child);

    impl Daemon {
        fn stop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            self.stop();
        }
    }

    #[test]
    fn asks_the_sound_server_for_the_card_and_gives_it_back() {
        let daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is needed for this test");
        let mut address = String::new();
        let mut daemon = Daemon(daemon);
        let out = daemon.0.stdout.take().unwrap();
        BufReader::new(out).read_line(&mut address).unwrap();
        let bus = || Builder::address(address.trim());

        for gives in [true, false] {
            let owner = bus().serve_at("/org/freedesktop/ReserveDevice1/Audio7", Owner { gives });
            let owner = block_on(owner.build()).unwrap();
            // Like `Builder::name`, but nobody can take it without asking.
            let flags = RequestNameFlags::DO_NOT_QUEUE;
            block_on(owner.request_name_with_flags(NAME, flags)).unwrap();
            let has_owner = || {
                let proxy = block_on(zbus::fdo::DBusProxy::new(&owner)).unwrap();
                block_on(proxy.name_has_owner(NAME.try_into().unwrap())).unwrap()
            };
            let reservation = Reservation::get(bus(), 7);
            assert!(has_owner());
            if gives {
                let reservation = reservation.unwrap().unwrap();
                assert!(block_on(owner.release_name(NAME)).is_ok_and(|had| !had));
                // It wants the card back at once, and needs an answer.
                let asked = Instant::now();
                let reply = block_on(owner.call_method(
                    Some(NAME),
                    "/org/freedesktop/ReserveDevice1/Audio7",
                    Some("org.freedesktop.ReserveDevice1"),
                    "RequestRelease",
                    &-20,
                ));
                assert!(!reply.unwrap().body().deserialize::<bool>().unwrap());
                assert!(asked.elapsed() < Duration::from_secs(1));
                drop(reservation);
                assert!(!has_owner());
            } else {
                assert!(reservation.is_err());
            }
        }
        // Nobody has it.
        assert!(Reservation::get(bus(), 7).unwrap().is_some());
        // No bus at all.
        daemon.stop();
        assert!(Reservation::get(bus(), 7).unwrap().is_none());
    }
}

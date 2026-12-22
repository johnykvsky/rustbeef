//! Loudness that was measured before and written into the tags.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayGainMode {
    #[default]
    Off,
    /// Albums are equally loud. Quiet tracks of an album stay quiet.
    Album,
    /// All tracks are equally loud.
    Track,
}

/// Gains in dB. Peaks as a share of full scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayGain {
    pub track_gain: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_gain: Option<f32>,
    pub album_peak: Option<f32>,
}

impl ReplayGain {
    /// Takes over what is missing here.
    pub fn or(self, other: Self) -> Self {
        Self {
            track_gain: self.track_gain.or(other.track_gain),
            track_peak: self.track_peak.or(other.track_peak),
            album_gain: self.album_gain.or(other.album_gain),
            album_peak: self.album_peak.or(other.album_peak),
        }
    }

    /// By a name like REPLAYGAIN_TRACK_GAIN. False if it is something else.
    pub(crate) fn set(&mut self, name: &str, value: &str) -> bool {
        let to = match name.to_ascii_uppercase().as_str() {
            "REPLAYGAIN_TRACK_GAIN" => &mut self.track_gain,
            "REPLAYGAIN_TRACK_PEAK" => &mut self.track_peak,
            "REPLAYGAIN_ALBUM_GAIN" => &mut self.album_gain,
            "REPLAYGAIN_ALBUM_PEAK" => &mut self.album_peak,
            _ => return false,
        };
        *to = to.or(number(value));
        true
    }

    /// What to multiply the sound with. Never so much that it clips.
    pub fn factor(&self, mode: ReplayGainMode) -> f32 {
        let track = self.track_gain.map(|gain| (gain, self.track_peak));
        let album = self.album_gain.map(|gain| (gain, self.album_peak));
        let known = match mode {
            ReplayGainMode::Off => None,
            ReplayGainMode::Album => album.or(track),
            ReplayGainMode::Track => track.or(album),
        };
        let Some((gain, peak)) = known else {
            return 1.0;
        };
        // Without a peak nobody knows how much louder it can get.
        let limit = peak.filter(|&p| p > 0.0).map_or(1.0, |p| 1.0 / p);
        10f32.powf(gain.clamp(-60.0, 60.0) / 20.0).min(limit)
    }
}

/// "-7.25 dB"
pub(crate) fn number(value: &str) -> Option<f32> {
    let end = value.trim().trim_end_matches(|c: char| c.is_alphabetic());
    let number: f32 = end.trim().replace(',', ".").parse().ok()?;
    number.is_finite().then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_as_programs_write_them() {
        for (text, want) in [
            ("-7.25 dB", Some(-7.25)),
            ("+1.5dB", Some(1.5)),
            (" 0,988 ", Some(0.988)),
            ("0.5", Some(0.5)),
            ("dB", None),
            ("NaN", None),
            ("", None),
        ] {
            assert_eq!(number(text), want, "{text}");
        }
    }

    #[test]
    fn gain_never_makes_the_sound_clip() {
        let mut gain = ReplayGain {
            track_gain: Some(6.0206),
            track_peak: Some(0.8),
            album_gain: Some(-6.0206),
            album_peak: None,
        };
        assert_eq!(gain.factor(ReplayGainMode::Off), 1.0);
        assert!((gain.factor(ReplayGainMode::Album) - 0.5).abs() < 1e-4);
        assert_eq!(gain.factor(ReplayGainMode::Track), 1.25);
        gain.track_peak = None;
        assert_eq!(gain.factor(ReplayGainMode::Track), 1.0);
        gain.album_gain = None;
        gain.track_gain = Some(-20.0);
        assert!((gain.factor(ReplayGainMode::Album) - 0.1).abs() < 1e-6);
        assert_eq!(ReplayGain::default().factor(ReplayGainMode::Track), 1.0);
    }
}

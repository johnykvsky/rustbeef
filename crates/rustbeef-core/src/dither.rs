//! Rounds to 16 bit without distortion.

/// The steps of 16 bit audio in a range of 1.
const STEPS: f32 = 32_768.0;

/// Sound that fits into 16 bit already passes unchanged. For everything else, a little noise is
/// added before rounding (TPDF dither), so that the error is a steady hiss far below the music
/// instead of distortion that follows it.
pub struct Dither(u64);

impl Default for Dither {
    fn default() -> Self {
        Self(0x9e37_79b9_7f4a_7c15)
    }
}

impl Dither {
    /// To 16 bit.
    pub fn reduce(&mut self, sound: &mut [f32]) {
        let fits = |s: &f32| (s * STEPS).fract() == 0.0 && (-1.0..1.0).contains(s);
        if sound.iter().all(fits) {
            return;
        }
        for s in sound {
            let noise = self.random() - self.random();
            *s = (*s * STEPS + noise).round().clamp(-STEPS, STEPS - 1.0) / STEPS;
        }
    }

    /// From 0 to 1 (xorshift).
    fn random(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u32 << 24) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_bit_sound_is_untouched() {
        let all: Vec<f32> = (i16::MIN..=i16::MAX)
            .map(|i| f32::from(i) / STEPS)
            .collect();
        let mut out = all.clone();
        Dither::default().reduce(&mut out);
        assert!(out == all);
    }

    #[test]
    fn a_tone_below_one_step_survives_as_a_tone() {
        // Plain rounding would leave nothing but silence.
        let tone = |i: usize| (i as f32 * 0.05).sin() * 0.4 / STEPS;
        let mut out: Vec<f32> = (0..200_000).map(tone).collect();
        Dither::default().reduce(&mut out);
        assert!(out.iter().all(|s| (s * STEPS).fract() == 0.0));
        let both: f64 = (0..out.len()).map(|i| f64::from(out[i] * tone(i))).sum();
        let alone: f64 = (0..out.len()).map(|i| f64::from(tone(i)).powi(2)).sum();
        assert!((both / alone - 1.0).abs() < 0.05, "{}", both / alone);
    }

    #[test]
    fn too_loud_sound_is_limited() {
        let mut out = [1.5, -1.5, 0.1];
        Dither::default().reduce(&mut out);
        assert_eq!(out[..2], [1.0 - 1.0 / STEPS, -1.0]);
    }
}

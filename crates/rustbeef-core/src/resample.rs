//! Streaming sample rate conversion of interleaved stereo.
//!
//! The delay of the filter is removed, and N input frames give exactly `out_len(N)` output
//! frames, so tracks joined in one resampler, or in several, stay gapless.

use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

use crate::{Error, Result};

pub struct Resampler {
    from: u32,
    to: u32,
    /// None if the rates are the same.
    fft: Option<Fft<f32>>,
    input: Vec<f32>,
    scratch: Vec<f32>,
    /// Output frames still to drop: the delay of the filter.
    skip: usize,
    taken: u64,
    given: u64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Result<Self> {
        let fft = if from == to {
            None
        } else {
            let fft = Fft::new(from as usize, to as usize, 1024, 2, FixedSync::Input);
            Some(fft.map_err(|e| Error::Output(e.to_string()))?)
        };
        let skip = fft.as_ref().map_or(0, |f| f.output_delay());
        let scratch = vec![0.0; fft.as_ref().map_or(0, |f| f.output_frames_max() * 2)];
        Ok(Self {
            from,
            to,
            fft,
            input: Vec::new(),
            scratch,
            skip,
            taken: 0,
            given: 0,
        })
    }

    pub fn input_rate(&self) -> u32 {
        self.from
    }

    /// Output frames that belong to all input so far, whether already returned or not.
    pub fn out_len(&self) -> u64 {
        (u128::from(self.taken) * u128::from(self.to)).div_ceil(u128::from(self.from)) as u64
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.taken += input.len() as u64 / 2;
        if self.fft.is_none() {
            self.given = self.taken;
            out.extend_from_slice(input);
            return Ok(());
        }
        self.input.extend_from_slice(input);
        self.run(false, out)
    }

    /// Returns the rest. The resampler must not be used afterwards.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        while self.fft.is_some() && self.given < self.out_len() {
            self.run(true, out)?;
        }
        Ok(())
    }

    fn run(&mut self, flush: bool, out: &mut Vec<f32>) -> Result<()> {
        let limit = self.out_len();
        let Some(fft) = &mut self.fft else {
            return Ok(());
        };
        let fail = |e: String| Error::Output(e);
        let mut used = 0;
        loop {
            let need = fft.input_frames_next();
            let have = self.input.len() / 2 - used;
            if have < need && !flush {
                break;
            }
            let frames = have.min(need);
            // The adapter wants a full chunk; `partial_len` says how much of it counts.
            if frames < need {
                self.input.resize((used + need) * 2, 0.0);
            }
            let chunk = &self.input[used * 2..(used + need) * 2];
            let source = InterleavedSlice::new(chunk, 2, need).map_err(|e| fail(e.to_string()))?;
            let capacity = self.scratch.len() / 2;
            let mut target = InterleavedSlice::new_mut(&mut self.scratch, 2, capacity)
                .map_err(|e| fail(e.to_string()))?;
            let indexing = Indexing::new().partial_len(frames);
            let (_, made) = fft
                .process_into_buffer(&source, &mut target, Some(&indexing))
                .map_err(|e| fail(e.to_string()))?;
            used += need;
            let drop = self.skip.min(made);
            self.skip -= drop;
            let keep = ((made - drop) as u64).min(limit - self.given) as usize;
            out.extend_from_slice(&self.scratch[drop * 2..(drop + keep) * 2]);
            self.given += keep as u64;
            if frames < need {
                break;
            }
        }
        self.input.drain(..used * 2);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let s = (std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).sin() * 0.5;
                [s as f32, -s as f32]
            })
            .collect()
    }

    fn convert(from: u32, to: u32, input: &[f32], block: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to).unwrap();
        let mut out = Vec::new();
        for chunk in input.chunks(block * 2) {
            resampler.process(chunk, &mut out).unwrap();
        }
        resampler.finish(&mut out).unwrap();
        assert_eq!(out.len() as u64 / 2, resampler.out_len());
        out
    }

    #[test]
    fn keeps_time_and_level() {
        for (from, to) in [
            (44_100, 48_000),
            (96_000, 48_000),
            (48_000, 44_100),
            (22_050, 48_000),
        ] {
            let input = sine(from, 997.0, from as usize);
            let out = convert(from, to, &input, 777);
            let want = sine(to, 997.0, to as usize);
            assert_eq!(out.len(), want.len(), "{from} -> {to}");
            // The very edges ring, because the sine starts and stops there.
            let worst = (2000..out.len() - 2000)
                .map(|i| (out[i] - want[i]).abs())
                .fold(0.0, f32::max);
            assert!(worst < 1e-4, "{from} -> {to}: off by {worst}");
        }
    }

    #[test]
    fn block_size_does_not_matter() {
        let input = sine(44_100, 440.0, 20_000);
        assert_eq!(
            convert(44_100, 48_000, &input, 1),
            convert(44_100, 48_000, &input, 20_000)
        );
    }

    #[test]
    fn same_rate_is_untouched() {
        let input = sine(44_100, 440.0, 5_000);
        assert_eq!(convert(44_100, 44_100, &input, 100), input);
    }

    #[test]
    fn tiny_and_empty_input() {
        assert!(convert(44_100, 48_000, &[], 10).is_empty());
        assert_eq!(convert(44_100, 48_000, &[0.1, 0.1], 10).len(), 4);
    }
}

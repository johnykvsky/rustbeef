//! The rustbeef icon, drawn in code so that the window needs no image file: two white notes on
//! a rust-red disc. `data/rustbeef.svg` is the same picture.

/// RGBA pixels of an `n`×`n` icon.
pub fn rgba(n: usize) -> Vec<u8> {
    // Drawn on a 64-unit grid, with 4x4 samples per pixel for smooth edges.
    const SAMPLES: usize = 4;
    let step = 64.0 / (n * SAMPLES) as f32;
    let mut out = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        for x in 0..n {
            let (mut disc, mut white) = (0u32, 0u32);
            for i in 0..SAMPLES * SAMPLES {
                let at =
                    |pixel: usize, sample: usize| ((pixel * SAMPLES + sample) as f32 + 0.5) * step;
                let (fx, fy) = (at(x, i % SAMPLES), at(y, i / SAMPLES));
                if (fx - 32.0).hypot(fy - 32.0) < 31.0 {
                    disc += 1;
                    white += u32::from(is_note(fx, fy));
                }
            }
            let mix = |c: u32| ((c * (disc - white) + 255 * white) / disc.max(1)) as u8;
            let alpha = disc * 255 / (SAMPLES * SAMPLES) as u32;
            out.extend([mix(0xb5), mix(0x45), mix(0x1e), alpha as u8]);
        }
    }
    out
}

fn is_note(x: f32, y: f32) -> bool {
    let head = |cx: f32| ((x - cx) / 6.5).hypot((y - 44.0) / 5.0) < 1.0;
    let stem = |left: f32| (left..left + 4.0).contains(&x) && (18.0..44.0).contains(&y);
    let beam = (24.0..46.0).contains(&x) && (16.0..24.0).contains(&y);
    head(21.5) || head(39.5) || stem(24.0) || stem(42.0) || beam
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_disc_with_notes() {
        let n = 64;
        let pixels = super::rgba(n);
        assert_eq!(pixels.len(), n * n * 4);
        let at = |x: usize, y: usize| &pixels[(y * n + x) * 4..][..4];
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(35, 20), [255, 255, 255, 255]);
        assert_eq!(at(32, 55), [0xb5, 0x45, 0x1e, 255]);
    }
}

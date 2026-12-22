//! Decodes the files of scripts/make-fixtures.sh.

use std::path::PathBuf;

use rustbeef_core::{Decoder, Error};

const FRAMES: u64 = 3 * 44_100;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn rest(decoder: &mut Decoder) -> Vec<f32> {
    let mut out = Vec::new();
    while decoder.read(&mut out, 5000).unwrap() > 0 {}
    out
}

fn decoded(name: &str) -> Vec<f32> {
    rest(&mut Decoder::open(fixture(name)).unwrap())
}

fn worst(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max)
}

#[test]
fn every_format_has_the_right_length_and_sound() {
    let wav = decoded("full.wav");
    assert_eq!(wav.len() as u64, FRAMES * 2);
    assert!(decoded("full.flac") == wav);
    assert!(decoded("tagged.aiff") == decoded("a.flac"));
    assert!(decoded("deep.m4a") == decoded("deep.flac"));
    for name in ["full.mp3", "full.ogg", "full.m4a"] {
        let sound = decoded(name);
        assert_eq!(sound.len(), wav.len(), "{name}");
        let off = worst(&sound, &wav);
        assert!(off < 0.05, "{name}: off by {off}");
    }
}

#[test]
fn info() {
    let info = |name: &str| Decoder::open(fixture(name)).unwrap().info().clone();
    for (name, codec, bits) in [
        ("full.wav", "PCM", Some(16)),
        ("full.flac", "FLAC", Some(16)),
        ("full.mp3", "MP3", None),
        ("full.ogg", "Vorbis", None),
        ("full.m4a", "AAC", None),
        ("deep.m4a", "ALAC", Some(24)),
    ] {
        let info = info(name);
        assert_eq!(
            (
                info.codec.as_str(),
                info.bits,
                info.sample_rate,
                info.channels,
                info.frames
            ),
            (codec, bits, 44_100, 2, Some(FRAMES)),
            "{name}"
        );
    }
    assert_eq!(info("full.wav").kbps, Some(1411));
    assert_eq!(info("tagged.aiff").bits, Some(16));
}

#[test]
fn seek_is_exact() {
    for name in [
        "full.wav",
        "full.flac",
        "full.mp3",
        "full.ogg",
        "full.m4a",
        "deep.m4a",
        "noheader.mp3",
    ] {
        let whole = decoded(name);
        let mut decoder = Decoder::open(fixture(name)).unwrap();
        // Forwards, backwards, block edges, the very beginning and the last frame.
        for frame in [
            70_000,
            1,
            0,
            1152,
            131_000,
            61_234,
            4096,
            FRAMES - 1,
            30_000,
            30_001,
        ] {
            decoder.seek(frame).unwrap();
            assert_eq!(decoder.position(), frame, "{name}");
            let sound = rest(&mut decoder);
            let want = &whole[frame as usize * 2..];
            assert_eq!(sound.len(), want.len(), "{name} from {frame}");
            let off = worst(&sound, want);
            assert!(off < 1e-5, "{name} from {frame}: off by {off}");
        }
    }
}

#[test]
fn seek_is_exact_in_a_long_ogg() {
    let whole = decoded("long.ogg");
    let frames = whole.len() as u64 / 2;
    assert_eq!(frames, 20 * 44_100);
    let mut decoder = Decoder::open(fixture("long.ogg")).unwrap();
    for i in 1..60 {
        // All over the file, and more often near its end.
        let frame = if i % 2 == 0 {
            i * 14_653
        } else {
            frames - i * i * 97
        };
        decoder.seek(frame).unwrap();
        let mut sound = Vec::new();
        while sound.len() < 20_000 && decoder.read(&mut sound, 5000).unwrap() > 0 {}
        let off = worst(&sound, &whole[frame as usize * 2..]);
        assert!(off < 1e-5, "from {frame}: off by {off}");
    }
}

#[test]
fn seek_past_the_end_is_the_end() {
    for name in [
        "full.wav",
        "full.flac",
        "full.mp3",
        "full.ogg",
        "full.m4a",
        "deep.m4a",
        "noheader.mp3",
    ] {
        let mut decoder = Decoder::open(fixture(name)).unwrap();
        decoder.seek(FRAMES * 10).unwrap();
        assert!(rest(&mut decoder).is_empty(), "{name}");
        // And back.
        decoder.seek(0).unwrap();
        assert!(!rest(&mut decoder).is_empty(), "{name}");
    }
}

#[test]
fn an_mp3_without_a_length_is_not_cut_off() {
    // Encoder delay and padding cannot be known, so there is a bit more, but never less.
    assert!(decoded("noheader.mp3").len() as u64 >= FRAMES * 2);
}

#[test]
fn other_files_are_refused() {
    for path in ["Cargo.toml", "src", "nothing-here.mp3"] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
        assert!(
            matches!(Decoder::open(&path), Err(Error::Unsupported | Error::Io(_))),
            "{path:?}"
        );
    }
}

#[test]
fn a_truncated_file_plays_as_far_as_it_goes() {
    let dir = std::env::temp_dir().join(format!("rustbeef-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["full.wav", "full.flac", "full.mp3", "full.ogg"] {
        let data = std::fs::read(fixture(name)).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, &data[..data.len() / 2]).unwrap();
        let mut decoder = Decoder::open(&path).unwrap();
        let mut out = Vec::new();
        while matches!(decoder.read(&mut out, 5000), Ok(n) if n > 0) {}
        assert!(out.len() as u64 > FRAMES / 2, "{name}: only {}", out.len());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every FLAC file carries the MD5 of the music that went into it.
#[test]
fn flac_checksums_are_right() {
    use md5::{Digest, Md5};
    for name in [
        "full.flac",
        "a.flac",
        "b.flac",
        "tagged.flac",
        "embedded.flac",
    ] {
        let file = std::fs::read(fixture(name)).unwrap();
        assert_eq!(&file[..4], b"fLaC");
        // The last 16 bytes of the first block, which is 34 long.
        let want = &file[8 + 18..8 + 34];
        assert_ne!(want, [0; 16]);
        let numbers = decoded(name).into_iter().map(|s| (s * 32_768.0) as i16);
        let bytes: Vec<u8> = numbers.flat_map(i16::to_le_bytes).collect();
        assert_eq!(Md5::digest(bytes).as_slice(), want, "{name}");
    }
}

#[test]
fn replay_gain_tags() {
    for name in ["gain.flac", "gain.ogg", "gain.mp3"] {
        let mut decoder = Decoder::open(fixture(name)).unwrap();
        let gain = decoder.replay_gain();
        let found = (
            gain.track_gain,
            gain.track_peak,
            gain.album_gain,
            gain.album_peak,
        );
        let want = (Some(-6.02), Some(0.4), Some(3.0), Some(0.9));
        assert_eq!(found, want, "{name}");
        assert_eq!(decoder.replay_gain(), gain);
        assert!(!rest(&mut decoder).is_empty());
    }
}

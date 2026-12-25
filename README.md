# rustbeef

[![CI](https://github.com/johnykvsky/rustbeef/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnykvsky/rustbeef/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-lightgrey)
[![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-orange)](https://www.rust-lang.org)
[![GUI: egui](https://img.shields.io/badge/GUI-egui-blue)](https://github.com/emilk/egui)
[![Audio: Symphonia](https://img.shields.io/badge/audio-Symphonia-green)](https://github.com/pdeljanov/Symphonia)

Simple, fast local music player for Linux with bit-perfect playback, written in Rust: FLAC, ALAC, WAV,
AIFF, MP3, AAC, Ogg Vorbis, cue sheets, no gaps between tracks

![Screenshot](rustbeef.jpg)

rustbeef is a small music player for people who keep their music as files on their own disk. Add a
folder, press play, and that's it. There is one window with one playlist, the controls are where you
expect them, and nothing needs to be set up first.

It takes the sound seriously: it can send your lossless files to the sound device exactly as they
are, and it always tells you if that is what happens.

It is meant to stay out of the way: it starts quickly, uses very little of the computer while
playing, remembers where you stopped, and never changes or deletes your music files. It works
entirely offline and has no accounts, streaming, plugins or themes.

It is inspired by [DeaDBeeF](https://deadbeef.sourceforge.io/), but written from scratch and shares
no code with it.

## Sound quality

- **Bit-perfect playback.** Choose a sound device, and rustbeef opens it directly, past the mixer of
  the desktop: every file at its own sample rate, with nothing converted and nothing mixed in, as long
  as the device supports the rate.
- **No guessing.** While playing, the status bar shows the way of the sound, and says "bit-perfect"
  only if nothing at all is changed. Hover over it to see the reasons.
- **Gapless.** Live albums, classical music and cue sheets play through without a gap, as long as the
  sample rate stays the same.
- **Clean conversion where it cannot be avoided.** Distortion and noise are around -136 dB, far below
  what can be heard, and 1 dB of headroom keeps loud music from clipping.
- **Dither** for 16-bit devices, but only if the sound does not fit into 16 bit as it is.
- **ReplayGain**, if you want it: evens out the loudness of albums or tracks from the tags of the
  files or the cue sheet, and never so much that it clips. Off by default, because it changes the sound.
- **Tested, not just claimed.** The tests compare what is sent to the device with the original file,
  byte by byte (16 bit at 44.1 kHz, 24 bit at 96 and 192 kHz), and check the checksums inside FLAC
  files.

What the status bar can say:

| Status bar | Meaning |
|---|---|
| `✓ Bit-perfect: 44.1 kHz / 16 bit » device` | The device gets exactly the numbers in the file |
| `44.1 kHz / 16 bit » device, volume 30 %` | Sent directly, but the volume changes the numbers |
| `44.1 kHz / 16 bit » device, converted to 48 kHz` | Sent directly, but the device cannot do 44.1 kHz |
| `48 kHz / 24 bit » system, not bit-perfect` | rustbeef changes nothing, but the sound server mixes it with other programs |
| `44.1 kHz / 16 bit » system, converted to 48 kHz` | Shared with other programs, at the rate of the desktop |

See [Bit-perfect playback](#bit-perfect-playback) for how to set it up.

## Features

**Playing**

- FLAC, ALAC, WAV, AIFF, MP3, AAC (M4A) and Ogg Vorbis, without gaps between tracks
- Cue sheets, as separate files or inside a FLAC, with one audio file or one per track; old sheets
  that are not in UTF-8 are read as well
- Shuffle, and repeat for one track or all
- Media keys and the player controls of the desktop (MPRIS)

**Playlist**

- Add files or whole folders, from the window, the file manager or the command line
- A file that is in the playlist already is not added again; turn off *Menu → Skip duplicates* if you
  want it twice. Only the path of the file is compared, not its content or tags: a copy of the same
  song in another folder is added as another track
- Select several tracks, drag them to another place, or sort them by title, artist, album and more
- *Play next* in the menu of a track puts it, or all selected ones, behind the current track
- Find tracks as you type
- Open and save M3U and M3U8 playlists
- Saved automatically: the next start brings back the playlist, the track and the position
- If the drive with the music is not connected, rustbeef stops after 20 tracks that cannot be played,
  and goes on once the drive is back

**Window**

- Light and dark mode, following the desktop
- Icon in the system tray: the music goes on when the window is closed
- Details of the selected track, the number of tracks and the total time, always in sight
- Everything important can be done from the keyboard

## Installation

You need Rust 1.95 or newer ([rustup](https://rustup.rs/)), `make`, a C compiler, `pkg-config` and
the ALSA development files:

| Distribution   | Packages                                          |
|----------------|---------------------------------------------------|
| Debian, Ubuntu | `sudo apt install build-essential pkg-config libasound2-dev` |
| Fedora         | `sudo dnf install gcc make pkgconf alsa-lib-devel` |
| Arch, Manjaro  | `sudo pacman -S --needed base-devel alsa-lib`     |

```sh
git clone https://github.com/johnykvsky/rustbeef.git
cd rustbeef
make install        # for you alone, in ~/.local (no sudo)
```

This installs the program, a menu entry and an icon. For all users:

```sh
make build && sudo make install PREFIX=/usr/local
```

`make uninstall` removes it again (with the same `PREFIX`). Your playlist is kept in
`~/.local/state/rustbeef`.

## Usage

Start it from the menu, or with files, folders, cue sheets or playlists:

```sh
rustbeef ~/Music/some-album
```

They are added to the playlist, and the first of them is played. With *Menu → Enqueue by default*
they are only added. If rustbeef is running already, the open window takes them.

| Key                         | What it does                          |
|-----------------------------|---------------------------------------|
| Space                       | Play or pause                         |
| Enter, double click         | Play the selected track               |
| Ctrl + Left / Right         | Previous / next track                 |
| Left / Right                | 5 seconds back / forward              |
| Ctrl + Up / Down            | Volume                                |
| Up / Down, Page, Home, End  | Select a track                        |
| Shift or Ctrl + click       | Select several                        |
| Shift + Up / Down           | Select more or fewer                  |
| Alt + Up / Down, or drag    | Move the selected tracks              |
| Ctrl + A                    | Select all                            |
| Delete                      | Remove from the playlist              |
| Ctrl + F                    | Find (Enter plays the first, Esc ends) |
| Ctrl + O                    | Add files                             |
| Ctrl + S                    | Save the playlist                     |
| Esc                         | Hide the window in the system tray (ends a search first) |
| Ctrl + Q                    | Quit                                  |

### System tray

Esc and the close button only hide the window, and the music goes on. Click the icon in the tray to
show or hide the window, click it with the middle button to pause, or use its menu. Starting rustbeef
again also brings the window back. To quit, press Ctrl + Q or choose *Quit* in one of the menus.

Without the icon, the close button quits and Esc does nothing. That is so if you turn off
*Menu → Tray icon*, or if the desktop has no tray (GNOME needs the AppIndicator extension).

A window cannot hide itself on Wayland, so with the tray icon turned on, rustbeef runs through
XWayland there. After turning the icon on, start rustbeef again.

## Bit-perfect playback

Normally rustbeef plays through the sound server of the desktop, together with all other programs.
The server usually runs at one sample rate, often 48 kHz, so music from CDs (44.1 kHz) is converted.

To send the files unchanged:

1. Turn your amplifier or headphones down.
2. Choose your device in *Menu → Sound output*.
3. Set the volume of rustbeef to 100 %, and leave *Menu → Even out loudness* off.
4. Play a lossless file (FLAC, ALAC, WAV or AIFF). The status bar should say "Bit-perfect", highlighted and with a check mark.

Some things to know:

- **Mind the volume.** The volume of the desktop may not apply any more, so rustbeef starts
  at 30 % with a new device. After that it remembers the volume of every device.
- No other program can use the device while rustbeef plays. It is free again a few seconds after
  you pause or stop.
- There is a short pause between two tracks if their sample rates differ. Tracks with the same rate
  still play without a gap.
- A device can only do the rates it was made for. Many built-in sound chips only do 48 kHz; the
  status bar tells you.

If you prefer to share the device, PipeWire can switch the rate itself while nothing else plays.
List the rates that your device supports in `~/.config/pipewire/pipewire.conf.d/rates.conf`, and
rustbeef uses them after PipeWire was restarted:

```
context.properties = {
    default.clock.allowed-rates = [ 44100 48000 88200 96000 ]
}
```

## Known limits

- On Wayland without the tray icon, files cannot be dropped into the window. Use the Add buttons.
- If an album is one big file with a cue sheet, a saved M3U playlist always contains the whole album,
  even if you had only some of its tracks in the list. The M3U format cannot name a part of a file.
  The playlist that rustbeef remembers by itself is not affected.
- HE-AAC, which some internet radio recordings use, is not supported, and neither are files with copy
  protection.
- 32-bit files are played with 24 bit, and more than two channels are mixed to stereo.
- Sorting changes the playlist itself, and there is no undo. To get albums back in order, use
  *Menu → Sort by → File path* (this works if your file names start with track numbers).

## Development

`make` lists all targets. The most useful ones:

```sh
make run ARGS="~/Music/some-album"
make check          # formatting, clippy and all tests
make screenshots    # draws the window into target/screenshots
```

The tests need `dbus-daemon`, but no screen and no sound card. The code is in two crates:
`rustbeef-core` (decoding, playback, playlist, cue sheets) and `rustbeef` (the window).

## License

[MIT](LICENSE)

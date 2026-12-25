//! Everything in rustbeef that is not the window.

pub mod controller;
pub mod cue;
pub mod decode;
mod direct;
mod dither;
pub mod library;
pub mod m3u;
mod mp4;
mod output;
pub mod player;
pub mod playlist;
mod render;
pub mod replay_gain;
mod resample;
pub mod store;
pub mod tags;
mod text;

pub use controller::{Controller, Folders};
pub use decode::{AudioInfo, Decoder};
pub use direct::{Device, devices};
pub use library::{AUDIO, Scan, scan};
pub use player::{Event, PlayState, Player, Signal, Status, Track};
pub use playlist::{Column, Item, Playlist, Repeat};
pub use replay_gain::{ReplayGain, ReplayGainMode};
pub use store::Store;
pub use tags::Tags;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("not a supported audio file")]
    Unsupported,
    #[error("the file is damaged: {0}")]
    Damaged(String),
    #[error("no sound output: {0}")]
    Output(String),
}

pub type Result<T> = std::result::Result<T, Error>;

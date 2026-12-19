//! Lógica do Playlist DL, usada pela CLI e pelo app com interface.

pub mod lyrics;
pub mod pipeline;
pub mod score;
pub mod sources;
pub mod tags;
pub mod youtube;
pub mod ytmusic;

pub use youtube::AudioFormat;
pub use sources::{Collection, Kind, Source, Track};
pub use pipeline::{
    parse_positions, run, run_batch, search_candidates, track_file, Choice, Event, Override, RunOptions, Settings, Sink, Summary,
    TrackStatus,
};
pub use sources::Batch;

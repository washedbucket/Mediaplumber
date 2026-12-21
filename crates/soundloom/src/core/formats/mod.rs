//! Containers: tracks, packets and the `FormatReader` trait.

pub mod probe;

use crate::core::codecs::CodecParameters;
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::meta::Tag;
use crate::core::units::{Time, TimeBase, TimeStamp};

#[derive(Clone, Copy, Debug, Default)]
pub struct FormatOptions {
    pub prebuild_seek_index: bool,
    pub seek_index_fill_rate: u16,
    pub enable_gapless: bool,
}

/// Names of a container format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatInfo {
    pub format: FormatId,
    pub short_name: &'static str,
    pub long_name: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FormatId(u32);

impl FormatId {
    pub const fn new(id: u32) -> FormatId {
        FormatId(id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackType {
    Audio,
    Video,
    Subtitle,
}

/// One elementary stream in a container.
#[derive(Clone, Debug, Default)]
pub struct Track {
    pub id: u32,
    pub codec_params: Option<CodecParameters>,
    pub language: Option<String>,
    pub time_base: Option<TimeBase>,
    pub num_frames: Option<u64>,
    pub start_ts: TimeStamp,
    pub delay: Option<u32>,
    pub padding: Option<u32>,
}

impl Track {
    pub fn new(id: u32) -> Track {
        Track { id, ..Track::default() }
    }

    pub fn track_type(&self) -> Option<TrackType> {
        self.codec_params.as_ref().map(|CodecParameters::Audio(_)| TrackType::Audio)
    }
}

/// A unit of coded data for one track.
#[derive(Clone, Debug, Default)]
pub struct Packet {
    pub track_id: u32,
    pub pts: TimeStamp,
    pub dts: i64,
    pub dur: u64,
    pub trim_start: u32,
    pub trim_end: u32,
    pub data: Box<[u8]>,
}

impl Packet {
    pub fn new(track_id: u32, pts: TimeStamp, dur: u64, data: impl Into<Box<[u8]>>) -> Packet {
        Packet { track_id, pts, dts: pts as i64, dur, data: data.into(), ..Packet::default() }
    }

    pub fn track_id(&self) -> u32 {
        self.track_id
    }

    pub fn buf(&self) -> &[u8] {
        &self.data
    }
}

/// How exact a seek has to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekMode {
    /// Land on the packet that holds the target; the caller trims the rest.
    Accurate,
    /// Land on any packet at or before the target.
    Coarse,
}

/// Where to seek.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeekTo {
    Time { time: Time, track_id: Option<u32> },
    TimeStamp { ts: TimeStamp, track_id: u32 },
}

/// Where a seek landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekedTo {
    pub track_id: u32,
    pub required_ts: TimeStamp,
    pub actual_ts: TimeStamp,
}

/// Reads packets out of a container.
pub trait FormatReader: Send + Sync {
    fn format_info(&self) -> &FormatInfo;

    fn tracks(&self) -> &[Track];

    /// The first track of a kind.
    fn default_track(&self, track_type: TrackType) -> Option<&Track> {
        self.tracks().iter().find(|t| t.track_type() == Some(track_type))
    }

    /// The tags read from the file (empty when it has none or the format is not covered).
    fn metadata(&self) -> &[Tag] {
        &[]
    }

    /// The next packet, or `None` at the end of the stream.
    fn next_packet(&mut self) -> Result<Option<Packet>>;

    /// Moves the reader so the next packet of `track_id` starts at or before `ts` and holds it. Readers that can seek
    /// override this; the default says the stream is not seekable.
    fn seek_ts(&mut self, _track_id: u32, _ts: TimeStamp) -> Result<TimeStamp> {
        Err(Error::SeekError(SeekErrorKind::Unseekable))
    }

    /// Seeks every track close to a time or timestamp. After it, `next_packet` continues from the landing point.
    fn seek(&mut self, _mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        let (track_id, required_ts) = match to {
            SeekTo::TimeStamp { ts, track_id } => (track_id, ts),
            SeekTo::Time { time, track_id } => {
                let track = match track_id {
                    Some(id) => self.tracks().iter().find(|t| t.id == id),
                    None => self.default_track(TrackType::Audio),
                }
                .ok_or(Error::SeekError(SeekErrorKind::InvalidTrack))?;
                let base = track.time_base.ok_or(Error::SeekError(SeekErrorKind::Unseekable))?;
                (track.id, base.calc_timestamp(time))
            }
        };
        if !self.tracks().iter().any(|t| t.id == track_id) {
            return Err(Error::SeekError(SeekErrorKind::InvalidTrack));
        }
        let actual_ts = self.seek_ts(track_id, required_ts)?;
        Ok(SeekedTo { track_id, required_ts, actual_ts })
    }
}

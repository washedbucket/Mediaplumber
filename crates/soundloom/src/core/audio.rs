//! Audio buffers and their layout: channels, sample rate and sample conversion.

use std::ops::BitOr;

/// Speaker positions as a bit set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Position(u32);

impl Position {
    pub const FRONT_LEFT: Position = Position(1 << 0);
    pub const FRONT_RIGHT: Position = Position(1 << 1);
    pub const FRONT_CENTER: Position = Position(1 << 2);
    pub const LFE1: Position = Position(1 << 3);
    pub const REAR_LEFT: Position = Position(1 << 4);
    pub const REAR_RIGHT: Position = Position(1 << 5);
    pub const FRONT_LEFT_CENTER: Position = Position(1 << 6);
    pub const FRONT_RIGHT_CENTER: Position = Position(1 << 7);
    pub const REAR_CENTER: Position = Position(1 << 8);
    pub const SIDE_LEFT: Position = Position(1 << 9);
    pub const SIDE_RIGHT: Position = Position(1 << 10);

    /// The first `n` speaker positions, for streams that only say how many channels they have.
    pub const fn from_count(n: u32) -> Option<Position> {
        if n > 11 { None } else { Some(Position((1 << n) - 1)) }
    }

    pub const fn empty() -> Position {
        Position(0)
    }

    pub const fn bits(&self) -> u32 {
        self.0
    }

    pub const fn from_bits_truncate(bits: u32) -> Position {
        Position(bits)
    }

    pub fn count(&self) -> usize {
        self.0.count_ones() as usize
    }

    pub fn contains(&self, other: Position) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Position {
    type Output = Position;
    fn bitor(self, rhs: Position) -> Position {
        Position(self.0 | rhs.0)
    }
}

/// The channel layout of a stream.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Channels {
    Positioned(Position),
    Discrete(u16),
}

impl Channels {
    pub fn count(&self) -> usize {
        match self {
            Channels::Positioned(p) => p.count(),
            Channels::Discrete(n) => *n as usize,
        }
    }

    /// The usual layout for a channel count (WAV/FLAC order), or discrete channels past 8.
    pub fn for_count(n: usize) -> Channels {
        use Position as P;
        let p = match n {
            1 => P::FRONT_CENTER,
            2 => P::FRONT_LEFT | P::FRONT_RIGHT,
            3 => P::FRONT_LEFT | P::FRONT_RIGHT | P::FRONT_CENTER,
            4 => P::FRONT_LEFT | P::FRONT_RIGHT | P::REAR_LEFT | P::REAR_RIGHT,
            5 => P::FRONT_LEFT | P::FRONT_RIGHT | P::FRONT_CENTER | P::REAR_LEFT | P::REAR_RIGHT,
            6 => P::FRONT_LEFT | P::FRONT_RIGHT | P::FRONT_CENTER | P::LFE1 | P::REAR_LEFT | P::REAR_RIGHT,
            7 => {
                P::FRONT_LEFT
                    | P::FRONT_RIGHT
                    | P::FRONT_CENTER
                    | P::LFE1
                    | P::REAR_CENTER
                    | P::SIDE_LEFT
                    | P::SIDE_RIGHT
            }
            8 => {
                P::FRONT_LEFT
                    | P::FRONT_RIGHT
                    | P::FRONT_CENTER
                    | P::LFE1
                    | P::REAR_LEFT
                    | P::REAR_RIGHT
                    | P::SIDE_LEFT
                    | P::SIDE_RIGHT
            }
            n => return Channels::Discrete(n.min(u16::MAX as usize) as u16),
        };
        Channels::Positioned(p)
    }
}

/// Sample rate and channel layout of decoded audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSpec {
    rate: u32,
    channels: Channels,
}

impl AudioSpec {
    pub fn new(rate: u32, channels: Channels) -> AudioSpec {
        AudioSpec { rate, channels }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> &Channels {
        &self.channels
    }
}

/// A sample type decoded audio can be copied out as. Values come from floats in -1..1.
pub trait Sample: Copy + Default + 'static {
    fn from_f32(v: f32) -> Self;
}

impl Sample for f32 {
    fn from_f32(v: f32) -> f32 {
        v
    }
}

impl Sample for f64 {
    fn from_f32(v: f32) -> f64 {
        v as f64
    }
}

impl Sample for i16 {
    fn from_f32(v: f32) -> i16 {
        (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
    }
}

impl Sample for i32 {
    fn from_f32(v: f32) -> i32 {
        (v.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0).round() as i32
    }
}

impl Sample for u8 {
    fn from_f32(v: f32) -> u8 {
        ((v.clamp(-1.0, 1.0) * 127.5) + 127.5).round() as u8
    }
}

/// Current limit: decoded audio is always held as interleaved f32, upgrade to typed planar buffers if 32-bit integer
/// precision must survive decoding.
/// A borrowed view of one decoded packet.
pub struct GenericAudioBufferRef<'a> {
    pub(crate) spec: &'a AudioSpec,
    pub(crate) samples: &'a [f32],
}

impl<'a> GenericAudioBufferRef<'a> {
    pub fn spec(&self) -> &AudioSpec {
        self.spec
    }

    pub fn num_planes(&self) -> usize {
        self.spec.channels.count()
    }

    /// Frames (samples per channel) in this buffer.
    pub fn frames(&self) -> usize {
        self.samples.len() / self.spec.channels.count().max(1)
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Replaces `dst` with the interleaved samples.
    pub fn copy_to_vec_interleaved<S: Sample>(&self, dst: &mut Vec<S>) {
        dst.clear();
        dst.extend(self.samples.iter().map(|&v| S::from_f32(v)));
    }

    /// Writes interleaved samples into `dst`, which must hold `frames() * channels` values.
    pub fn copy_to_slice_interleaved<S: Sample>(&self, dst: &mut [S]) {
        for (d, &v) in dst.iter_mut().zip(self.samples) {
            *d = S::from_f32(v);
        }
    }

    /// Writes each channel into its own vector.
    pub fn copy_to_vecs_planar<S: Sample>(&self, dst: &mut [Vec<S>]) {
        let ch = self.spec.channels.count().max(1);
        for (c, plane) in dst.iter_mut().enumerate().take(ch) {
            plane.clear();
            plane.extend(self.samples.iter().skip(c).step_by(ch).map(|&v| S::from_f32(v)));
        }
    }
}

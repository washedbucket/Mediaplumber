//! Time units.

pub type TimeStamp = u64;
pub type Duration = u64;

/// Seconds per timestamp tick, as a fraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeBase {
    pub numer: u32,
    pub denom: u32,
}

impl TimeBase {
    pub fn new(numer: u32, denom: u32) -> TimeBase {
        TimeBase { numer, denom }
    }

    /// Seconds for a timestamp.
    pub fn calc_time(&self, ts: TimeStamp) -> f64 {
        ts as f64 * self.numer as f64 / self.denom.max(1) as f64
    }
}

/// A point in time: whole seconds and a fraction of a second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Time {
    pub seconds: u64,
    pub frac: f64,
}

impl Time {
    pub const fn new(seconds: u64, frac: f64) -> Time {
        Time { seconds, frac }
    }

    pub fn from_secs_f64(secs: f64) -> Time {
        let secs = secs.max(0.0);
        Time { seconds: secs.trunc() as u64, frac: secs.fract() }
    }

    pub fn as_secs_f64(&self) -> f64 {
        self.seconds as f64 + self.frac
    }
}

impl TimeBase {
    /// The timestamp that is closest to a time, rounded down.
    pub fn calc_timestamp(&self, time: Time) -> TimeStamp {
        (time.as_secs_f64() * self.denom as f64 / self.numer.max(1) as f64) as TimeStamp
    }
}

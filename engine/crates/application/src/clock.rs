//! Clock implementations shared by the command and agent paths.
pub use world::clock::Clock;
use world::clock::Now;

/// The wall clock at the current local offset (read on every call, so daylight saving
/// changes take effect without a restart).
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalClock;

impl Clock for LocalClock {
    fn now(&self) -> Now {
        let t = chrono::Local::now();
        Now::new(t.timestamp_millis(), t.offset().local_minus_utc() / 60)
    }
}

/// A fixed instant, for tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct FixedClock(pub Now);

#[cfg(test)]
impl Clock for FixedClock {
    fn now(&self) -> Now {
        self.0
    }
}

//! The pause between ticks, and the follower's backoff on a `LeaseError`
//! (`plans/the-background-modules.md`, "`heat`", follower cadence; #1272
//! item 4, ADR-1804).
//!
//! **A HEALTHY NOT-HOLDER KEEPS THE FAST CADENCE.** A replica that is told
//! another replica holds the lease waits [`ACQUIRE_RETRY`] (2 s), so it takes
//! a released or lapsed lease within seconds.
//!
//! **A FAILING STORE BACKS OFF.** While heat-db does not answer, the delay
//! doubles from [`ACQUIRE_RETRY`] up to [`TICK`] (2, 4, 8, 16, 20, 20 ... s).
//! Any tick that heat-db answered resets it to 2 s.
//!
//! **THE WARN IS RATE-LIMITED.** The pacer says to log when the delay has
//! changed since the last warn, or when one [`TICK`] of waiting has passed.
//!
//! **A FAILED PASS BACKS OFF** ([`Backoff`], #1269 item 2, ADR-1872,
//! ADR-1876). After a pass that ended `unavailable` or `misconfigured`, the
//! next pass waits [`TICK`], then 40 s, 80 s ... up to [`MAX_BACKOFF`] (one
//! hour). A `lease_lost` pass does not back off. An `ok` pass resets it. The
//! holder still ticks every [`TICK`] while it waits, so it renews its lease.
//!
//! The pacer holds no clock and does not sleep: it takes a [`Tick`] and
//! returns the [`Pause`], so a test needs no sleep.

use std::time::Duration;

use crate::job::Tick;
use crate::metrics::Outcome;
use crate::schedule::{ACQUIRE_RETRY, TICK};

/// The longest wait between two passes after failed passes: one hour.
pub const MAX_BACKOFF: Duration = Duration::from_secs(3_600);

/// The wait before the next pass, after consecutive failed passes.
///
/// It starts at [`TICK`], doubles after each failed pass, and stops at
/// [`MAX_BACKOFF`]. It lives in the process and starts over on a restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backoff {
    /// The wait set by the last failed pass, `None` while no pass has failed.
    current: Option<Duration>,
}

impl Backoff {
    /// A backoff with no failed pass.
    pub fn new() -> Self {
        Self::default()
    }

    /// A pass failed: the wait before the next pass.
    pub fn failed(&mut self) -> Duration {
        let next = self
            .current
            .map_or(TICK, |last| (last * 2).min(MAX_BACKOFF));
        self.current = Some(next);
        next
    }

    /// A pass ended `ok`. Returns whether the backoff was running.
    pub fn reset(&mut self) -> bool {
        self.current.take().is_some()
    }
}

/// What the loop does after a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pause {
    /// How long to wait before the next tick.
    pub delay: Duration,
    /// Whether to log the store failure at warn level now.
    pub warn: bool,
}

/// The state of the backoff.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pacer {
    /// The delay of the last `StoreDown` tick, `None` while the store answers.
    failing_delay: Option<Duration>,
    /// The delay at the last warn of this outage.
    warned_delay: Option<Duration>,
    /// The time waited since the last warn of this outage.
    since_warn: Duration,
}

impl Pacer {
    /// A pacer with no outage.
    pub fn new() -> Self {
        Self::default()
    }

    /// The pause after `tick`.
    pub fn after(&mut self, tick: Tick) -> Pause {
        if tick != Tick::StoreDown {
            *self = Self::default();
            let delay = match tick {
                Tick::NotHolder | Tick::Ran(Outcome::Ok) => ACQUIRE_RETRY,
                _ => TICK,
            };
            return Pause { delay, warn: false };
        }
        let delay = self
            .failing_delay
            .map_or(ACQUIRE_RETRY, |last| (last * 2).min(TICK));
        self.failing_delay = Some(delay);
        self.since_warn += delay;
        let warn = self.warned_delay != Some(delay) || self.since_warn >= TICK;
        if warn {
            self.warned_delay = Some(delay);
            self.since_warn = Duration::ZERO;
        }
        Pause { delay, warn }
    }
}

//! When the nightly pass runs: the clock, the UTC date and hour, and the
//! once-a-day rule (stage H2, `plans/the-background-modules.md`, "`heat`").
//!
//! **ONCE PER UTC DAY, AT THE HOUR OR THE FIRST TICK AFTER IT.** A replica
//! that holds the lease runs the pass when the UTC hour is at or past
//! `SCHEDULE_HOUR_UTC` and it has not completed a pass on that UTC date. A
//! missed night is not caught up: each pass applies one night's factor.
//!
//! **THE DATE OF THE LAST PASS IS KEPT IN MEMORY.** A restart, or another
//! replica, does not know it and runs the pass again on the same date. Every
//! call of that pass carries the same key as before, so memory-db replays it
//! (D9) and each memory decays once a night.
//!
//! The clock is a trait so that the tests inject one. The civil date is
//! computed here from Unix seconds; it needs no date crate.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How often the loop ticks. Not a knob: the plan's Knobs table names none,
/// and a tick only decides whether the pass is due and keeps the lease. 20 s
/// is below the lease's minimum TTL of 30 s (`LEASE_SECONDS`), so a holder
/// that ticks renews its lease before the lease lapses.
pub const TICK: Duration = Duration::from_secs(20);

/// How soon a replica that does NOT hold the lease tries again (stage H3).
/// Not a knob either. The H3 criteria give the other replica 5 s to take a
/// released lease, and `LEASE_SECONDS` + 5 s to take a lapsed one; at [`TICK`]
/// it could wait 20 s. A try is one `AcquireLease` row statement in heat-db.
/// The holder keeps [`TICK`], so a failing pass is not retried any faster.
pub const ACQUIRE_RETRY: Duration = Duration::from_secs(2);

const SECONDS_PER_DAY: u64 = 86_400;

/// The time source of the job and of the lease double.
pub trait Clock: Send + Sync + 'static {
    /// The current time.
    fn now(&self) -> SystemTime;
}

/// The system clock, the production [`Clock`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

impl<C: Clock> Clock for std::sync::Arc<C> {
    fn now(&self) -> SystemTime {
        (**self).now()
    }
}

/// A date in the proleptic Gregorian calendar, in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcDate {
    year: i64,
    month: u8,
    day: u8,
}

impl UtcDate {
    /// The date with these parts. No check: the caller passes a real date.
    pub const fn new(year: i64, month: u8, day: u8) -> Self {
        Self { year, month, day }
    }

    /// The UTC date of `time`. A time before 1970 gives 1970-01-01.
    pub fn of(time: SystemTime) -> Self {
        let days = seconds_since_epoch(time) / SECONDS_PER_DAY;
        Self::from_days(i64::try_from(days).unwrap_or(i64::MAX))
    }

    /// The civil date `days` days after 1970-01-01 (H. Hinnant's
    /// `civil_from_days`).
    fn from_days(days: i64) -> Self {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self {
            year,
            month: u8::try_from(month).unwrap_or(1),
            day: u8::try_from(day).unwrap_or(1),
        }
    }
}

/// `YYYY-MM-DD`, the form the idempotency key carries.
impl fmt::Display for UtcDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// The UTC hour of `time`, 0 to 23.
pub fn utc_hour(time: SystemTime) -> u8 {
    let hour = (seconds_since_epoch(time) % SECONDS_PER_DAY) / 3_600;
    u8::try_from(hour).unwrap_or(0)
}

/// The date a pass is due for at `now`, or `None`.
///
/// Due when the UTC hour of `now` is at or past `hour_utc` and no pass
/// completed on the UTC date of `now`.
pub fn due(now: SystemTime, hour_utc: u8, last_done: Option<UtcDate>) -> Option<UtcDate> {
    let today = UtcDate::of(now);
    (utc_hour(now) >= hour_utc && last_done != Some(today)).then_some(today)
}

/// The seconds of `time` since the Unix epoch, as a float, for the
/// last-success gauge.
pub fn unix_seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn seconds_since_epoch(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn the_epoch_is_1970_01_01() {
        assert_eq!(UtcDate::of(at(0)).to_string(), "1970-01-01");
    }

    #[test]
    fn a_leap_day_and_the_day_after_it() {
        // 2024-02-29T00:00:00Z and 2024-03-01T00:00:00Z.
        assert_eq!(UtcDate::of(at(1_709_164_800)).to_string(), "2024-02-29");
        assert_eq!(UtcDate::of(at(1_709_251_200)).to_string(), "2024-03-01");
    }

    #[test]
    fn the_last_second_of_a_year_and_the_first_of_the_next() {
        // 2026-12-31T23:59:59Z and 2027-01-01T00:00:00Z.
        assert_eq!(UtcDate::of(at(1_798_761_599)).to_string(), "2026-12-31");
        assert_eq!(UtcDate::of(at(1_798_761_600)).to_string(), "2027-01-01");
        assert_eq!(utc_hour(at(1_798_761_599)), 23);
        assert_eq!(utc_hour(at(1_798_761_600)), 0);
    }

    #[test]
    fn a_century_that_is_not_a_leap_year() {
        // 2100-03-01T00:00:00Z: 2100 has no 29 February.
        assert_eq!(UtcDate::of(at(4_107_542_400)).to_string(), "2100-03-01");
    }

    #[test]
    fn due_only_at_or_after_the_hour_and_once_a_date() {
        // 2026-12-27T01:59:59Z, 02:00:00Z.
        let before = at(1_798_336_799);
        let after = at(1_798_336_800);
        let today = UtcDate::new(2026, 12, 27);
        assert_eq!(due(before, 2, None), None);
        assert_eq!(due(after, 2, None), Some(today));
        assert_eq!(due(after, 2, Some(today)), None);
        assert_eq!(due(after, 2, Some(UtcDate::new(2026, 12, 26))), Some(today));
    }
}

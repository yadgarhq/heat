//! The follower's pause after a tick, and its backoff on a `LeaseError`
//! (#1272 item 4, ADR-1804). The pacer takes a tick and returns the pause, so
//! the tests need no clock and no sleep.

use std::time::Duration;

use yadgar_heat::job::Tick;
use yadgar_heat::metrics::Outcome;
use yadgar_heat::pacing::{Backoff, Pacer, MAX_BACKOFF};
use yadgar_heat::schedule::{ACQUIRE_RETRY, TICK};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A store that never answers: 2, 4, 8, 16, then 20 s for ever.
#[test]
fn a_failing_store_doubles_the_delay_up_to_tick() {
    let mut pacer = Pacer::new();
    let delays: Vec<Duration> = (0..8).map(|_| pacer.after(Tick::StoreDown).delay).collect();
    let expect: Vec<Duration> = [2, 4, 8, 16, 20, 20, 20, 20].map(secs).into();
    assert_eq!(delays, expect);
    assert_eq!(ACQUIRE_RETRY, secs(2));
    assert_eq!(TICK, secs(20));
}

/// A healthy store that says another replica holds the lease: 2 s, always.
#[test]
fn a_healthy_not_holder_keeps_the_fast_cadence() {
    let mut pacer = Pacer::new();
    for _ in 0..10 {
        assert_eq!(pacer.after(Tick::NotHolder).delay, ACQUIRE_RETRY);
    }
}

/// The first answer from the store ends the backoff.
#[test]
fn a_success_resets_the_delay_to_two_seconds() {
    let mut pacer = Pacer::new();
    for _ in 0..6 {
        pacer.after(Tick::StoreDown);
    }
    assert_eq!(pacer.after(Tick::NotHolder).delay, ACQUIRE_RETRY);
    assert_eq!(pacer.after(Tick::StoreDown).delay, secs(2), "starts over");
    assert_eq!(pacer.after(Tick::StoreDown).delay, secs(4));
}

/// Any tick that holds the lease also proves the store answered.
#[test]
fn a_holder_tick_resets_the_delay_too() {
    for tick in [
        Tick::NotDue,
        Tick::Ran(Outcome::Ok),
        Tick::Ran(Outcome::Unavailable),
    ] {
        let mut pacer = Pacer::new();
        for _ in 0..4 {
            pacer.after(Tick::StoreDown);
        }
        pacer.after(tick);
        assert_eq!(pacer.after(Tick::StoreDown).delay, secs(2), "{tick:?}");
    }
}

/// The holder's cadence is unchanged: 2 s after an ok pass, TICK otherwise.
#[test]
fn the_holder_cadence_is_unchanged() {
    let mut pacer = Pacer::new();
    assert_eq!(pacer.after(Tick::Ran(Outcome::Ok)).delay, ACQUIRE_RETRY);
    assert_eq!(pacer.after(Tick::NotDue).delay, TICK);
    assert_eq!(pacer.after(Tick::Ran(Outcome::Unavailable)).delay, TICK);
    assert_eq!(pacer.after(Tick::Ran(Outcome::LeaseLost)).delay, TICK);
}

/// A warn when the delay changes, then once per TICK at the cap.
#[test]
fn the_warn_follows_a_change_of_delay_or_one_tick() {
    let mut pacer = Pacer::new();
    let warns: Vec<bool> = (0..12).map(|_| pacer.after(Tick::StoreDown).warn).collect();
    // 2, 4, 8, 16 each change the delay; every 20 s attempt is one TICK
    // after the last warn.
    assert_eq!(warns, vec![true; 12]);
}

/// A success logs no store warn, and the next outage warns at once.
#[test]
fn no_warn_without_a_store_error_and_a_new_outage_warns_again() {
    let mut pacer = Pacer::new();
    assert!(pacer.after(Tick::StoreDown).warn);
    assert!(!pacer.after(Tick::NotHolder).warn);
    assert!(!pacer.after(Tick::NotDue).warn);
    assert!(pacer.after(Tick::StoreDown).warn);
}

/// #1269 item 2, ADR-1872: 20, 40, 80 ... s, then one hour for ever.
#[test]
fn consecutive_failed_passes_double_the_wait_up_to_one_hour() {
    let mut backoff = Backoff::new();
    let waits: Vec<Duration> = (0..12).map(|_| backoff.failed()).collect();
    let expect: Vec<Duration> = [
        20, 40, 80, 160, 320, 640, 1_280, 2_560, 3_600, 3_600, 3_600, 3_600,
    ]
    .map(secs)
    .into();
    assert_eq!(waits, expect);
    assert_eq!(MAX_BACKOFF, secs(3_600));
}

/// An ok pass starts the sequence over at TICK.
#[test]
fn an_ok_pass_resets_the_wait_to_tick() {
    let mut backoff = Backoff::new();
    assert!(!backoff.reset(), "nothing was running");
    for _ in 0..5 {
        backoff.failed();
    }
    assert!(backoff.reset(), "it was running");
    assert_eq!(backoff.failed(), TICK);
    assert_eq!(backoff.failed(), secs(40));
}

/// A tick that waits out a backoff keeps the holder's cadence: TICK.
#[test]
fn a_backing_off_holder_still_ticks_every_tick() {
    assert_eq!(Pacer::new().after(Tick::BackingOff).delay, TICK);
}

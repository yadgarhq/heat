//! Stage H2, the schedule: once per UTC day, at the hour or the first tick
//! after it (`plans/the-background-modules.md` § H2).

mod job_support;

use std::time::Duration;

use job_support::{LeaseStore, Replica, Stub, TestClock, D_MIDNIGHT, HOUR};
use yadgar_heat::job::Tick;
use yadgar_heat::metrics::Outcome;

/// Criterion 3: after a pass on `D`, a tick on `D` sends nothing; a tick on
/// `D + 1` after the hour runs a pass with keys for `D + 1`.
#[tokio::test]
async fn one_pass_a_date_and_the_next_date_gets_new_keys() {
    let stub = Stub::start(30).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 10).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(stub.calls().len(), 30);

    clock.advance(Duration::from_secs(3_600));
    assert_eq!(a.job.tick().await, Tick::NotDue);
    assert_eq!(stub.calls().len(), 30, "no call on the same date");

    // D + 1, 03:00Z.
    clock.advance(Duration::from_secs(23 * 3_600));
    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    let calls = stub.calls();
    assert_eq!(calls.len(), 60);
    for call in &calls[30..] {
        let key = &call.request.idempotency.as_ref().unwrap().key;
        assert!(key.ends_with(":2026-12-28"), "a key for D + 1: {key}");
    }
}

/// Criterion 4: before the hour on `D`, no pass; at the first tick after
/// the hour, one.
#[tokio::test]
async fn no_pass_before_the_hour_and_one_at_the_first_tick_after_it() {
    let stub = Stub::start(30).await;
    // D, one second before HOUR:00:00Z.
    let clock = TestClock::at(D_MIDNIGHT + u64::from(HOUR) * 3_600 - 1);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 10).await;

    assert_eq!(a.job.tick().await, Tick::NotDue);
    assert!(stub.calls().is_empty() && stub.lists().is_empty());

    clock.advance(Duration::from_secs(1));
    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(stub.calls().len(), 30);
}

/// The key date is the date the pass started on, also when the pass
/// crosses midnight.
#[tokio::test]
async fn the_key_carries_the_date_the_pass_started_on() {
    let stub = Stub::start(30).await;
    // D, 23:59:59Z, with HOUR 2: due.
    let clock = TestClock::at(D_MIDNIGHT + 86_399);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 10).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    for call in stub.calls() {
        let key = call.request.idempotency.unwrap().key;
        assert!(key.ends_with(":2026-12-27"), "the start date: {key}");
    }
}

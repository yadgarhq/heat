//! A pass that ends `unavailable` backs off before the next pass
//! (#1269 item 2, ADR-1872). The holder keeps its lease while it waits.

mod job_support;

use std::time::Duration;

use job_support::{settings, LeaseStore, Replica, Stub, TestClock};
use tonic::Code;
use yadgar_heat::job::Tick;
use yadgar_heat::metrics::Outcome;

const GAUGE: &str = "yadgar_heat_backoff_seconds";
const FAILED: Tick = Tick::Ran(Outcome::Unavailable);

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A pass that always fails: the next pass waits 20, 40, 80 ... s. Nothing
/// replays while the backoff runs.
#[tokio::test]
async fn a_failed_pass_waits_20_then_40_then_80_seconds() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::Unavailable));
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;

    // (seconds to advance before the tick, expected tick, lists read, gauge)
    let steps: [(u64, Tick, usize, Option<f64>); 8] = [
        (0, FAILED, 1, Some(20.0)),
        (20, FAILED, 2, Some(40.0)),
        (20, Tick::BackingOff, 2, None),
        (20, FAILED, 3, Some(80.0)),
        (20, Tick::BackingOff, 3, None),
        (20, Tick::BackingOff, 3, None),
        (20, Tick::BackingOff, 3, None),
        (20, FAILED, 4, Some(160.0)),
    ];
    for (n, (advance, tick, lists, gauge)) in steps.into_iter().enumerate() {
        clock.advance(secs(advance));
        assert_eq!(a.job.tick().await, tick, "step {n}");
        assert_eq!(stub.lists().len(), lists, "step {n}");
        if let Some(gauge) = gauge {
            assert_eq!(a.snapshot().get(GAUGE, &[]), gauge, "step {n}");
        }
    }
}

/// An ok pass resets the wait: the next failure waits 20 s again.
#[tokio::test]
async fn an_ok_pass_resets_the_wait() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::Unavailable));
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;

    assert_eq!(a.job.tick().await, FAILED);
    clock.advance(secs(20));
    assert_eq!(a.job.tick().await, FAILED);
    assert_eq!(a.snapshot().get(GAUGE, &[]), 40.0);

    stub.behave(|b| b.list_always = None);
    clock.advance(secs(40));
    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(a.snapshot().get(GAUGE, &[]), 20.0, "reset to TICK");

    // The next night fails again: the wait starts at 20 s, not at 80 s.
    stub.behave(|b| b.list_always = Some(Code::Unavailable));
    clock.advance(secs(86_400));
    assert_eq!(a.job.tick().await, FAILED);
    assert_eq!(a.snapshot().get(GAUGE, &[]), 20.0);
    clock.advance(secs(20));
    assert_eq!(a.job.tick().await, FAILED, "20 s was the wait");
}

/// The holder ticks every TICK while it waits, so it renews the lease past
/// `LEASE_SECONDS`, and the other replica never takes it.
#[tokio::test]
async fn the_holder_keeps_renewing_its_lease_while_it_waits() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::Unavailable));
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;
    let mut b = Replica::new(&stub, lease.replica("b"), clock.clone(), 500).await;

    assert_eq!(a.job.tick().await, FAILED);
    clock.advance(secs(20));
    assert_eq!(a.job.tick().await, FAILED);
    clock.advance(secs(40));
    assert_eq!(a.job.tick().await, FAILED); // now waits 80 s
    let attempts = lease.attempts();
    let lists = stub.lists().len();
    for n in 0..4 {
        clock.advance(secs(20));
        assert_eq!(
            a.job.tick().await,
            if n < 3 { Tick::BackingOff } else { FAILED }
        );
        assert_eq!(b.job.tick().await, Tick::NotHolder, "tick {n}");
        assert_eq!(lease.holder().as_deref(), Some("a"), "tick {n}");
    }
    assert!(
        lease.attempts() >= attempts + 8,
        "a ticked the store each time"
    );
    assert_eq!(stub.lists().len(), lists + 1, "one pass in the 80 s wait");
    assert!(
        settings(500).lease_ttl < secs(160),
        "the wait outlasted the TTL"
    );
}

const MISCONFIGURED: Tick = Tick::Ran(Outcome::Misconfigured);

/// A pass that ends `misconfigured` waits like an `unavailable` one: 20, 40,
/// 80 ... s, and the gauge follows (ADR-1876).
#[tokio::test]
async fn a_misconfigured_pass_waits_20_then_40_then_80_seconds() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::PermissionDenied));
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;

    let steps: [(u64, Tick, usize, Option<f64>); 8] = [
        (0, MISCONFIGURED, 1, Some(20.0)),
        (20, MISCONFIGURED, 2, Some(40.0)),
        (20, Tick::BackingOff, 2, None),
        (20, MISCONFIGURED, 3, Some(80.0)),
        (20, Tick::BackingOff, 3, None),
        (20, Tick::BackingOff, 3, None),
        (20, Tick::BackingOff, 3, None),
        (20, MISCONFIGURED, 4, Some(160.0)),
    ];
    for (n, (advance, tick, lists, gauge)) in steps.into_iter().enumerate() {
        clock.advance(secs(advance));
        assert_eq!(a.job.tick().await, tick, "step {n}");
        assert_eq!(stub.lists().len(), lists, "step {n}");
        if let Some(gauge) = gauge {
            assert_eq!(a.snapshot().get(GAUGE, &[]), gauge, "step {n}");
        }
    }
}

/// An ok pass resets the wait that misconfigured passes built up.
#[tokio::test]
async fn an_ok_pass_resets_the_wait_after_misconfigured_passes() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::PermissionDenied));
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;

    assert_eq!(a.job.tick().await, MISCONFIGURED);
    clock.advance(secs(20));
    assert_eq!(a.job.tick().await, MISCONFIGURED);
    assert_eq!(a.snapshot().get(GAUGE, &[]), 40.0);

    stub.behave(|b| b.list_always = None);
    clock.advance(secs(40));
    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(a.snapshot().get(GAUGE, &[]), 20.0, "reset to TICK");

    stub.behave(|b| b.list_always = Some(Code::PermissionDenied));
    clock.advance(secs(86_400));
    assert_eq!(a.job.tick().await, MISCONFIGURED);
    assert_eq!(a.snapshot().get(GAUGE, &[]), 20.0);
    clock.advance(secs(20));
    assert_eq!(a.job.tick().await, MISCONFIGURED, "20 s was the wait");
}

/// A `lease_lost` pass is not a failure for pacing: the next pass starts one
/// tick later, every time, and the gauge never moves (ADR-1876).
#[tokio::test]
async fn a_lease_lost_pass_does_not_back_off() {
    let stub = Stub::start(2_500).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    lease.refuse_renew_after(0);
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;

    for n in 0..4 {
        assert_eq!(
            a.job.tick().await,
            Tick::Ran(Outcome::LeaseLost),
            "tick {n}"
        );
        assert_eq!(stub.lists().len(), n + 1, "tick {n}: a pass ran");
        assert_eq!(a.snapshot().get(GAUGE, &[]), 0.0, "tick {n}: no wait set");
        clock.advance(secs(20));
    }
}

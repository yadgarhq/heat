//! Stage H2, the lease: one replica acts, and a lost lease stops the pass
//! (`plans/the-background-modules.md` § H2). Stage H3 adds the renew inside a
//! page (#1269 item 1).

mod job_support;

use std::time::Duration;

use job_support::{settings, LeaseStore, Replica, Stub, TestClock};
use yadgar_heat::job::Tick;
use yadgar_heat::metrics::Outcome;

const HELD: &str = "yadgar_heat_lease_held";

/// Criterion 2: two replicas sharing `L` both tick after the hour: 2,500
/// calls in all, not 5,000; the gauge is 1 on one and 0 on the other.
#[tokio::test]
async fn two_replicas_sharing_the_lease_send_one_pass() {
    let stub = Stub::start(2_500).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;
    let mut b = Replica::new(&stub, lease.replica("b"), clock.clone(), 500).await;

    let (one, two) = tokio::join!(a.job.tick(), b.job.tick());
    let mut ticks = [one, two];
    ticks.sort_by_key(|t| format!("{t:?}"));
    assert_eq!(ticks, [Tick::NotHolder, Tick::Ran(Outcome::Ok)]);
    assert_eq!(stub.calls().len(), 2_500, "2,500 calls in all, not 5,000");

    let (snap_a, snap_b) = (a.snapshot(), b.snapshot());
    assert!(
        snap_a.has(HELD, &[]) && snap_b.has(HELD, &[]),
        "both set it"
    );
    let held = [snap_a.get(HELD, &[]), snap_b.get(HELD, &[])];
    let mut sorted = held;
    sorted.sort_by(f64::total_cmp);
    assert_eq!(sorted, [0.0, 1.0], "1 on one replica, 0 on the other");

    // The holder keeps the lease after its pass, so the other replica's
    // next tick on the same date, in either order, sends nothing more.
    assert!(lease.holder().is_some(), "the holder keeps the lease");
    b.job.tick().await;
    a.job.tick().await;
    b.job.tick().await;
    assert_eq!(stub.calls().len(), 2_500);
}

/// Criterion 11: `L` refuses a renew after the first page. No call for the
/// second page; the pass ends `lease_lost`.
#[tokio::test]
async fn a_refused_renew_stops_the_pass_before_the_next_page() {
    let stub = Stub::start(2_500).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    lease.refuse_renew_after(0);
    let mut a = Replica::new(&stub, lease.replica("a"), clock, 500).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::LeaseLost));
    assert_eq!(stub.calls().len(), 500, "the first page only");
    assert_eq!(stub.lists().len(), 1, "page 2 is not read either");
    let snap = a.snapshot();
    let lost = [("outcome", "lease_lost")];
    assert_eq!(snap.get("yadgar_heat_pass_total", &lost), 1.0);
    assert_eq!(a.job.last_done(), None, "a lost pass is not done");
}

/// A lease store that cannot answer: the gauge reads 0 and no call is sent.
#[tokio::test]
async fn an_unreachable_lease_store_sends_nothing() {
    let stub = Stub::start(10).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    lease.unreachable();
    let mut a = Replica::new(&stub, lease.replica("a"), clock, 500).await;

    assert_eq!(a.job.tick().await, Tick::NotHolder);
    assert!(stub.calls().is_empty() && stub.lists().is_empty());
    let snap = a.snapshot();
    assert!(snap.has(HELD, &[]), "the gauge is set");
    assert_eq!(snap.get(HELD, &[]), 0.0);
}

/// #1269 item 1 (decided in H3): a page that lasts longer than the lease does
/// not lose it. With `LEASE_SECONDS` 30 and each call taking 100 ms on the
/// test's clock, one page of 500 calls takes 50 s. Renewed only between pages,
/// the lease would lapse at 30 s and the pass would end `lease_lost` at page 2.
/// The pass renews once half the TTL has passed since the last renew, so it
/// keeps the lease and ends `ok`.
#[tokio::test]
async fn a_page_longer_than_the_lease_renews_inside_the_page() {
    let stub = Stub::start(1_000).await;
    let clock = TestClock::on_d_at(3);
    stub.behave(|b| b.move_clock = Some(clock.clone()));
    let lease = LeaseStore::new(clock.clone());
    let mut tight = settings(500);
    tight.lease_ttl = Duration::from_secs(30);
    let mut a = Replica::with_settings(&stub, lease.replica("a"), clock, tight).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(stub.calls().len(), 1_000, "both pages are sent");
    assert_eq!(lease.holder().as_deref(), Some("a"), "the holder keeps it");
}

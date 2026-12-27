//! Stage H3 of `plans/the-background-modules.md` (yadgarhq/docs): the lease
//! store client. OR2 is ruled (a): the store is `heat-db`. `S` is `heat-db` in
//! a throwaway instance (`store_support`).
//!
//! The four criteria of § H3, verbatim, one test each:
//!
//! - Given two heat processes against `S`, then at most one holds the lease at
//!   any time; after the holder stops renewing, the other acquires it within
//!   `LEASE_SECONDS` + 5 s.
//! - Given a holder that renews, then it keeps the lease for 3 ×
//!   `LEASE_SECONDS`.
//! - Given a holder that receives SIGTERM, then it releases the lease, and the
//!   other process acquires it within 5 s.
//! - Given `S` unreachable, then the process reports
//!   `yadgar_heat_lease_held` 0 and sends no `AdjustHeat` call.
//!
//! **ONE AT A TIME.** `S` keeps one `heat_lease` row in the one database the
//! engine gives, so the tests take [`ONE_ROW`] in turn. Each test ends with
//! the holder released (SIGTERM), so the next one starts with a free row. A
//! lease left by an earlier, failed run lapses within `LEASE_SECONDS`, which
//! the first wait of each test allows for.
//!
//! "Stops renewing" is a SIGKILL: a crashed holder releases nothing.

#[allow(unused_imports)]
mod job_support;
mod store_support;
mod support;

use std::time::Duration;

use job_support::Stub;
use store_support::{free_port, within, Heat, HeatDb, Pki, LEASE_SECONDS};

/// The single row, taken by each test in turn.
static ONE_ROW: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const LEASE: Duration = Duration::from_secs(LEASE_SECONDS);

/// How long the first holder may take to appear: a stale lease from an
/// earlier run lapses within `LEASE_SECONDS`, and the boot takes a moment.
const FIRST: Duration = Duration::from_secs(LEASE_SECONDS + 15);

/// Wait for exactly one of `a`, `b` to hold, and return them holder first.
fn holder_first<'h>(a: &'h mut Heat, b: &'h mut Heat) -> (&'h mut Heat, &'h mut Heat) {
    let found = within(FIRST, || a.holds() != b.holds());
    assert!(found.is_some(), "neither process acquired the lease");
    if a.holds() {
        (a, b)
    } else {
        (b, a)
    }
}

/// Criterion 1: at most one holds at any time; after the holder stops
/// renewing, the other acquires it within `LEASE_SECONDS` + 5 s.
#[tokio::test(flavor = "multi_thread")]
async fn at_most_one_holds_and_the_other_takes_over_a_lapsed_lease() {
    let _row = ONE_ROW.lock().await;
    let stub = Stub::start(10).await;
    let pki = Pki::mint();
    let s = HeatDb::start(&pki);
    let mut a = Heat::start(&pki, s.port, "heat-a", stub.addr);
    let mut b = Heat::start(&pki, s.port, "heat-b", stub.addr);

    let (holder, other) = holder_first(&mut a, &mut b);
    // Watch both for a while: never both at once.
    let both = within(Duration::from_secs(10), || holder.holds() && other.holds());
    assert_eq!(both, None, "both processes reported the lease held at once");

    holder.booted.kill();
    let took = within(LEASE + Duration::from_secs(10), || other.holds())
        .expect("the other process never acquired the lapsed lease");
    assert!(
        took <= LEASE + Duration::from_secs(5),
        "the other acquired it after {took:?}, more than LEASE_SECONDS + 5 s"
    );
    other.booted.terminate();
}

/// Criterion 2: a holder that renews keeps the lease for 3 × `LEASE_SECONDS`.
#[tokio::test(flavor = "multi_thread")]
async fn a_holder_that_renews_keeps_the_lease_for_three_ttls() {
    let _row = ONE_ROW.lock().await;
    let stub = Stub::start(10).await;
    let pki = Pki::mint();
    let s = HeatDb::start(&pki);
    let mut a = Heat::start(&pki, s.port, "heat-a", stub.addr);
    let mut b = Heat::start(&pki, s.port, "heat-b", stub.addr);

    let (holder, other) = holder_first(&mut a, &mut b);
    let lost = within(3 * LEASE, || !holder.holds() || other.holds());
    assert_eq!(
        lost, None,
        "the renewing holder lost the lease within 3 x TTL"
    );
    holder.booted.terminate();
    other.booted.terminate();
}

/// Criterion 3: a holder that receives SIGTERM releases the lease, and the
/// other process acquires it within 5 s.
#[tokio::test(flavor = "multi_thread")]
async fn a_holder_that_receives_sigterm_releases_and_the_other_takes_over() {
    let _row = ONE_ROW.lock().await;
    let stub = Stub::start(10).await;
    let pki = Pki::mint();
    let s = HeatDb::start(&pki);
    let mut a = Heat::start(&pki, s.port, "heat-a", stub.addr);
    let mut b = Heat::start(&pki, s.port, "heat-b", stub.addr);

    let (holder, other) = holder_first(&mut a, &mut b);
    holder.booted.terminate();
    let took = within(Duration::from_secs(10), || other.holds())
        .expect("the other process never acquired the released lease");
    assert!(
        took <= Duration::from_secs(5),
        "the other acquired it after {took:?}, more than 5 s"
    );
    let status = holder
        .booted
        .wait_for_exit("after SIGTERM", Duration::from_secs(30));
    assert!(status.success(), "SIGTERM exits 0: {status:?}");
    other.booted.terminate();
}

/// Criterion 4: with `S` unreachable, the process reports
/// `yadgar_heat_lease_held` 0 and sends no `AdjustHeat` call.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_store_holds_nothing_and_sends_nothing() {
    let _row = ONE_ROW.lock().await;
    let stub = Stub::start(10).await;
    let pki = Pki::mint();
    // Nothing listens on this port: `S` is unreachable.
    let mut a = Heat::start(&pki, free_port(), "heat-a", stub.addr);

    // The first tick can run before the exporter exists, and a holder ticks
    // again only after `TICK` (20 s): wait long enough to see either.
    let reported = within(Duration::from_secs(30), || a.held().is_some());
    assert!(reported.is_some(), "the gauge was never reported");
    // Several ticks: the pass is due from 00:00 UTC, so a process that
    // believed it held the lease would call memory at once.
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(a.held(), Some(0.0), "yadgar_heat_lease_held is 0");
    assert!(stub.calls().is_empty(), "no AdjustHeat call is sent");
    assert!(stub.lists().is_empty(), "no page is read either");
    a.booted.terminate();
}

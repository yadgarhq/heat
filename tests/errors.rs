//! Stage H2, the errors: what a refusal, a gone id, an outage, a cut-off call
//! and a misconfiguration do to a pass (`plans/the-background-modules.md`
//! § H2).

mod job_support;

use std::time::{Duration, Instant};

use job_support::memory::id;
use job_support::{LeaseStore, Replica, Stub, TestClock};
use tonic::Code;
use yadgar_heat::job::Tick;
use yadgar_heat::metrics::Outcome;

const PASSES: &str = "yadgar_heat_pass_total";
const SKIPPED: &str = "yadgar_heat_skipped_total";

async fn replica(stub: &Stub) -> Replica {
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    Replica::new(stub, lease.replica("a"), clock, 10).await
}

/// Criterion 6: a seeded refusal and a NOT_FOUND are counted; the pass goes
/// on and ends `ok`.
#[tokio::test]
async fn a_refusal_and_a_gone_id_are_counted_and_the_pass_goes_on() {
    let stub = Stub::start(30).await;
    stub.behave(|b| {
        b.refuse.insert(id(4));
        b.gone.insert(id(17));
    });
    let mut a = replica(&stub).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(stub.calls().len(), 30, "the pass goes on past both");
    let snap = a.snapshot();
    assert_eq!(snap.get(SKIPPED, &[("reason", "refused")]), 1.0);
    assert_eq!(snap.get(SKIPPED, &[("reason", "gone")]), 1.0);
    assert_eq!(snap.get("yadgar_heat_adjusted_total", &[]), 28.0);
    assert_eq!(snap.get(PASSES, &[("outcome", "ok")]), 1.0);
}

/// Criterion 8: UNAVAILABLE on the 10th call: no 11th call, `unavailable`;
/// the next tick runs the pass again from the first page.
#[tokio::test]
async fn unavailable_stops_the_pass_and_the_next_tick_starts_again() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.fail_nth = Some((10, Code::Unavailable)));
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 10).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Unavailable));
    assert_eq!(stub.calls().len(), 10, "no 11th call");
    let snap = a.snapshot();
    assert_eq!(snap.get(PASSES, &[("outcome", "unavailable")]), 1.0);
    assert_eq!(a.job.last_done(), None);

    // The first wait is one TICK (ADR-1872): the tick 20 s later reruns it.
    clock.advance(Duration::from_secs(20));
    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
    let lists = stub.lists();
    assert_eq!(lists[1].page_token, "", "the rerun reads the first page");
    let calls = stub.calls();
    assert_eq!(calls.len(), 40);
    assert_eq!(
        calls[10].request.id,
        id(0),
        "the rerun starts at the first id"
    );
    assert_eq!(calls[10].request, calls[0].request, "same key and payload");
}

/// An UNAVAILABLE on the enumeration stops the pass too, before any call.
#[tokio::test]
async fn an_unavailable_enumeration_stops_the_pass() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::Unavailable));
    let mut a = replica(&stub).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Unavailable));
    assert!(stub.calls().is_empty());
}

/// Criterion 9: a stub that answers after 30 s against a request timeout of
/// 14 s: the call is cut off at 14 s, `unavailable`. The stub also records
/// the `grpc-timeout` header heat sent (#1245).
#[tokio::test]
async fn a_call_is_cut_off_at_the_request_timeout() {
    let stub = Stub::start(3).await;
    stub.behave(|b| b.hold = Some(Duration::from_secs(30)));
    let mut a = replica(&stub).await;

    let started = Instant::now();
    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Unavailable));
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(14) && took < Duration::from_secs(20),
        "cut off at 14 s, took {took:?}"
    );
    let calls = stub.calls();
    assert_eq!(calls.len(), 1, "no call after the cut-off one");
    let header = calls[0].grpc_timeout.as_deref().expect("a grpc-timeout");
    let micros = grpc_timeout_micros(header);
    assert!(
        micros <= 14_000_000 && micros > 13_000_000,
        "grpc-timeout is the 14 s request timeout: {header}"
    );
}

/// The value of a `grpc-timeout` header in microseconds.
fn grpc_timeout_micros(header: &str) -> u64 {
    let (value, unit) = header.split_at(header.len() - 1);
    let value: u64 = value.parse().expect("a number");
    match unit {
        "H" => value * 3_600_000_000,
        "M" => value * 60_000_000,
        "S" => value * 1_000_000,
        "m" => value * 1_000,
        "u" => value,
        "n" => value / 1_000,
        other => panic!("unit {other}"),
    }
}

/// Criterion 10: PERMISSION_DENIED or UNIMPLEMENTED stops the pass with
/// `misconfigured`. UNAUTHENTICATED and INVALID_ARGUMENT do the same (the
/// plan's Failure semantics).
#[tokio::test]
async fn a_misconfiguration_stops_the_pass() {
    for code in [
        Code::PermissionDenied,
        Code::Unimplemented,
        Code::Unauthenticated,
        Code::InvalidArgument,
    ] {
        let stub = Stub::start(30).await;
        stub.behave(|b| b.always = Some(code));
        let mut a = replica(&stub).await;

        assert_eq!(
            a.job.tick().await,
            Tick::Ran(Outcome::Misconfigured),
            "{code:?}"
        );
        assert_eq!(stub.calls().len(), 1, "{code:?}: the pass stops at once");
        let snap = a.snapshot();
        assert_eq!(snap.get(PASSES, &[("outcome", "misconfigured")]), 1.0);
    }
}

/// The same on the enumeration.
#[tokio::test]
async fn a_misconfigured_enumeration_stops_the_pass() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.list_always = Some(Code::PermissionDenied));
    let mut a = replica(&stub).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Misconfigured));
    assert!(stub.calls().is_empty());
}

/// A code the plan does not class (here INTERNAL) stops the pass as
/// `unavailable`, so the next tick tries again.
#[tokio::test]
async fn an_unclassed_code_stops_the_pass_as_unavailable() {
    let stub = Stub::start(30).await;
    stub.behave(|b| b.fail_nth = Some((3, Code::Internal)));
    let mut a = replica(&stub).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Unavailable));
    assert_eq!(stub.calls().len(), 3);
}

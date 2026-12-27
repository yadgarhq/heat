//! Stage H2, the pass: what one leased pass sends, what a second replica
//! that takes over sends, what it never sends (a seeded id), its metrics, its
//! logs, and the RPCs `src/` can call (`plans/the-background-modules.md` § H2).

mod job_support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use job_support::memory::{id, scope};
use job_support::{LeaseStore, Replica, Stub, TestClock, D, FACTOR};
use yadgar_heat::job::Tick;
use yadgar_heat::metrics::Outcome;
use yadgar_heat::schedule::{unix_seconds, Clock};

/// Criterion 1: 2,500 ids, `BATCH_SIZE` 500: 2,500 calls, each with the
/// factor, delta 0, the enumerated Scope and the key `heat:<id>:<D>`; pages of
/// at most 500.
#[tokio::test]
async fn a_pass_sends_one_adjust_heat_per_id_with_the_nightly_key() {
    let stub = Stub::start(2_500).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock, 500).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));

    let calls = stub.calls();
    assert_eq!(calls.len(), 2_500);
    for (i, call) in calls.iter().enumerate() {
        let r = &call.request;
        assert_eq!(r.id, id(i));
        assert_eq!(r.decay, FACTOR, "decay is DECAY_FACTOR");
        assert_eq!(r.delta, 0.0, "delta is 0");
        assert_eq!(r.scope.as_ref(), Some(&scope(i)), "the enumerated Scope");
        let key = r.idempotency.as_ref().map(|k| k.key.as_str());
        assert_eq!(key, Some(format!("heat:{}:{D}", id(i)).as_str()));
    }
    let lists = stub.lists();
    assert_eq!(lists.len(), 5, "2,500 ids in pages of 500");
    for list in &lists {
        assert_eq!(list.page_size, 500, "the page size asked is BATCH_SIZE");
    }
}

/// Criterion 5: a replica stopped after 1,000 calls; a second takes `L` on
/// `D`. Its first 1,000 calls carry the same keys and payloads.
#[tokio::test]
async fn a_replica_that_takes_over_resends_the_same_keys_and_payloads() {
    let stub = Stub::start(2_500).await;
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;
    let mut b = Replica::new(&stub, lease.replica("b"), clock.clone(), 500).await;

    stub.behave(|b| b.hang_after = Some(1_000));
    let first = tokio::spawn(async move { a.job.tick().await });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while stub.calls().len() <= 1_000 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first replica sent {} calls, not 1,001, within 60 s",
            stub.calls().len()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    first.abort();
    let first_calls: Vec<_> = stub.calls().into_iter().take(1_000).collect();
    stub.behave(|b| b.hang_after = None);

    // `a` stops renewing; its lease lapses.
    clock.advance(Duration::from_secs(121));
    assert_eq!(b.job.tick().await, Tick::Ran(Outcome::Ok));
    assert_eq!(lease.holder().as_deref(), Some("b"));

    let second: Vec<_> = stub.calls().into_iter().skip(1_001).collect();
    assert_eq!(second.len(), 2_500);
    for (one, two) in first_calls.iter().zip(&second) {
        assert_eq!(one.request, two.request, "same key, same payload");
    }
}

/// Criterion 7 (seeds C20): the enumeration omits seeded `s`, so no call
/// names it, and its heat, version and claim keys do not move.
#[tokio::test]
async fn a_seeded_memory_is_never_named() {
    let stub = Stub::start(40).await;
    let s = "yadgar:memory:0193a000-0000-7000-8000-000000000007s";
    stub.insert_seeded(s, scope(7));
    let before = stub.row(s).expect("s is stored");
    let clock = TestClock::on_d_at(3);
    let lease = LeaseStore::new(clock.clone());
    let mut a = Replica::new(&stub, lease.replica("a"), clock, 10).await;

    assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));

    let calls = stub.calls();
    assert_eq!(calls.len(), 40, "every live non-seeded id");
    assert!(calls.iter().all(|c| c.request.id != s), "no call names s");
    assert_eq!(stub.row(s), Some(before), "s is unchanged");
}

/// A `MakeWriter` that keeps every line the subscriber writes.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// Criterion 12: the metrics of a pass of 2,500 calls; and no log line or
/// span field carries an id (#1247), with a refusal, a NOT_FOUND and an
/// UNAVAILABLE whose messages name an id.
#[test]
fn a_pass_counts_its_calls_and_logs_no_id() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_current_span(true)
        .with_span_list(true)
        .with_writer(captured.clone())
        .finish();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    tracing::subscriber::with_default(subscriber, || {
        rt.block_on(async {
            let stub = Stub::start(2_500).await;
            let clock = TestClock::on_d_at(3);
            let lease = LeaseStore::new(clock.clone());
            let mut a = Replica::new(&stub, lease.replica("a"), clock.clone(), 500).await;
            // Each call moves the clock 100 ms, so the pass's end is not its start.
            // A page then takes 50 s, inside the 120 s lease.
            let started = unix_seconds(clock.now());
            stub.behave(|b| b.move_clock = Some(clock.clone()));

            assert_eq!(a.job.tick().await, Tick::Ran(Outcome::Ok));
            stub.behave(|b| b.move_clock = None);
            let snap = a.snapshot();
            assert_eq!(snap.get("yadgar_heat_adjusted_total", &[]), 2_500.0);
            let ok = [("outcome", "ok")];
            assert_eq!(snap.get("yadgar_heat_pass_total", &ok), 1.0);
            assert_eq!(
                snap.get("yadgar_heat_last_success_timestamp_seconds", &[]),
                unix_seconds(clock.now()),
                "the gauge moves to the pass's end"
            );
            assert_eq!(
                unix_seconds(clock.now()) - started,
                250.0,
                "the pass took 250 s on the test's clock"
            );

            // The failure paths log too: each message below names an id.
            stub.behave(|b| {
                b.refuse.insert(id(1));
                b.gone.insert(id(2));
                b.fail_nth = Some((2_500 + 4, tonic::Code::Unavailable));
            });
            clock.advance(Duration::from_secs(86_400));
            let unavailable = Tick::Ran(Outcome::Unavailable);
            assert_eq!(a.job.tick().await, unavailable);
        });
    });

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(!text.is_empty(), "the pass logs something to capture");
    assert!(
        !text.contains("yadgar:memory:"),
        "a log line or span field carries an id:\n{text}"
    );
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).expect("directory is readable") {
        let path = entry.expect("entry is readable").path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The method names of the generated `MemoryServiceClient`, read from the
/// generated file: every `pub async fn` of the client.
fn client_methods() -> Vec<String> {
    let generated = files(Path::new(env!("OUT_DIR")))
        .into_iter()
        .find(|p| p.ends_with("client/yadgar.memoryapi.v1.rs"))
        .expect("the generated client is in OUT_DIR");
    let text = fs::read_to_string(generated).unwrap();
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("pub async fn "))
        .filter_map(|rest| rest.split(['(', '<']).next())
        .map(str::to_owned)
        .collect()
}

/// Criterion 13: the only `memoryapi` RPCs `src/` calls are the enumeration
/// verb and `AdjustHeat`.
#[test]
fn src_calls_only_list_heat_targets_and_adjust_heat() {
    let methods = client_methods();
    assert!(
        methods.len() >= 8,
        "the client's methods are read: {methods:?}"
    );
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut called = std::collections::BTreeSet::new();
    for path in files(&root) {
        let text = fs::read_to_string(&path).unwrap();
        for m in &methods {
            if text.contains(&format!(".{m}(")) {
                called.insert(m.clone());
            }
        }
    }
    let want: std::collections::BTreeSet<String> = ["adjust_heat", "list_heat_targets"]
        .map(String::from)
        .into();
    assert_eq!(called, want, "src/ calls exactly these client methods");
}

//! What the job's tests share (stage H2): a stub `memory`, the in-memory
//! `Lease` double, a clock the test moves, and a metrics snapshot.
//!
//! **THE STUB IS A REAL gRPC SERVER, WRITTEN BY HAND.** heat generates no
//! server for `MemoryService` (H0, `tests/proto_use.rs`), so the stub routes
//! the two paths heat calls through tonic's own `Grpc::unary`, as generated
//! code would. The job reaches it through the real generated client, on the
//! real channel `upstream::connect` builds. Every other path answers
//! `UNIMPLEMENTED`.

// Each test target compiles its own copy of this module and uses a subset of it.
#![allow(dead_code)]

pub mod lease;
pub mod memory;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use metrics_util::MetricKind;
use yadgar_heat::job::{Job, Settings};
use yadgar_heat::metrics::Metrics;
use yadgar_heat::schedule::Clock;

pub use lease::{LeaseStore, ReplicaLease};
pub use memory::Stub;

/// 2026-12-27T00:00:00Z, the date `D` of the tests.
pub const D_MIDNIGHT: u64 = 1_798_329_600;

/// The UTC date of [`D_MIDNIGHT`], as the key carries it.
pub const D: &str = "2026-12-27";

/// The hour every test schedules the pass at.
pub const HOUR: u8 = 2;

/// The decay factor every test sets, the estate's (OR7 (a)).
pub const FACTOR: f64 = 0.988;

/// A clock the test sets and moves, shared by the job and the lease double.
#[derive(Clone, Debug)]
pub struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    /// A clock at `seconds` after the Unix epoch.
    pub fn at(seconds: u64) -> Self {
        Self(Arc::new(Mutex::new(
            UNIX_EPOCH + Duration::from_secs(seconds),
        )))
    }

    /// A clock at `hour`:00:00Z on date `D`.
    pub fn on_d_at(hour: u64) -> Self {
        Self::at(D_MIDNIGHT + hour * 3_600)
    }

    /// Move the clock forward.
    pub fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        *now += by;
    }
}

impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        *self.0.lock().unwrap()
    }
}

/// The settings of a test: `BATCH_SIZE` `batch`, `LEASE_SECONDS` 120 and
/// `MEMORY_REQUEST_TIMEOUT_SECONDS` 14.
pub fn settings(batch: u32) -> Settings {
    Settings {
        decay_factor: FACTOR,
        schedule_hour_utc: HOUR,
        batch_size: batch,
        lease_ttl: Duration::from_secs(120),
        request_timeout: Duration::from_secs(14),
    }
}

/// A replica: a job and the recorder its metrics report to.
pub struct Replica {
    pub job: Job<ReplicaLease, TestClock>,
    pub recorder: Snapshotter,
}

impl Replica {
    /// A replica that dials `stub`, holds `lease` and reads `clock`.
    pub async fn new(stub: &Stub, lease: ReplicaLease, clock: TestClock, batch: u32) -> Self {
        Self::with_settings(stub, lease, clock, settings(batch)).await
    }

    /// A replica with exactly `settings`.
    pub async fn with_settings(
        stub: &Stub,
        lease: ReplicaLease,
        clock: TestClock,
        settings: Settings,
    ) -> Self {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let metrics = metrics::with_local_recorder(&recorder, Metrics::register);
        let channel = stub.channel().await;
        let job = Job::new(channel, lease, clock, settings, metrics);
        Self {
            job,
            recorder: snapshotter,
        }
    }

    /// One snapshot of this replica's metrics. A snapshot DRAINS the
    /// debugging recorder (each value is swapped to 0), so a counter reads
    /// what it rose by since the last snapshot. Take one per observation.
    pub fn snapshot(&self) -> Snap {
        Snap(self.recorder.snapshot().into_vec())
    }
}

/// A drained snapshot of one recorder.
pub struct Snap(
    Vec<(
        metrics_util::CompositeKey,
        Option<metrics::Unit>,
        Option<metrics::SharedString>,
        DebugValue,
    )>,
);

impl Snap {
    /// Whether a series `name` with exactly `labels` was registered.
    pub fn has(&self, name: &str, labels: &[(&str, &str)]) -> bool {
        self.find(name, labels).is_some()
    }

    /// The value of metric `name` with exactly `labels`, 0 if absent.
    pub fn get(&self, name: &str, labels: &[(&str, &str)]) -> f64 {
        match self.find(name, labels) {
            Some((MetricKind::Counter, DebugValue::Counter(v))) => *v as f64,
            Some((MetricKind::Gauge, DebugValue::Gauge(v))) => v.into_inner(),
            _ => 0.0,
        }
    }

    fn find(&self, name: &str, labels: &[(&str, &str)]) -> Option<(MetricKind, &DebugValue)> {
        let mut want: Vec<(String, String)> = labels
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect();
        want.sort();
        self.0.iter().find_map(|(key, _, _, value)| {
            let k = key.key();
            let mut got: Vec<(String, String)> = k
                .labels()
                .map(|l| (l.key().to_owned(), l.value().to_owned()))
                .collect();
            got.sort();
            (k.name() == name && got == want).then_some((key.kind(), value))
        })
    }
}

//! The job's metrics (stage H2, `plans/the-background-modules.md`,
//! "`heat`", Telemetry). Metrics only, as the sweeps: the D67 `KIND_JOB`
//! wide event waits for P6 (#910).
//!
//! **THE HANDLES ARE REGISTERED ONCE, AGAINST A RECORDER.** [`Metrics::register`]
//! takes them from the recorder in scope when it runs: the global one in the
//! binary, a test's own recorder under `metrics::with_local_recorder`. So two
//! replicas in one test process each report to their own recorder, and a
//! gauge of one cannot hide the other's.
//!
//! **NO LABEL CARRIES AN ID** (#1247). The labels are the closed sets below.

use ::metrics::{counter, gauge, Counter, Gauge};

/// How a pass ended: the `outcome` label of `yadgar_heat_pass_total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every page was read and every id was sent.
    Ok,
    /// `UNAVAILABLE`, `DEADLINE_EXCEEDED`, a cut-off call, a transport
    /// failure, or another code the plan does not class as misconfigured.
    Unavailable,
    /// `PERMISSION_DENIED`, `UNAUTHENTICATED`, `UNIMPLEMENTED` or
    /// `INVALID_ARGUMENT`.
    Misconfigured,
    /// A renew between pages failed.
    LeaseLost,
}

impl Outcome {
    /// Every outcome, in label order.
    pub const ALL: [Self; 4] = [
        Self::Ok,
        Self::Unavailable,
        Self::Misconfigured,
        Self::LeaseLost,
    ];

    /// The label value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unavailable => "unavailable",
            Self::Misconfigured => "misconfigured",
            Self::LeaseLost => "lease_lost",
        }
    }
}

/// Why one id was skipped: the `reason` label of `yadgar_heat_skipped_total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// `FAILED_PRECONDITION`: memory-db refuses a seeded memory (ADR-1708).
    Refused,
    /// `NOT_FOUND`: deleted or expired since the page was read.
    Gone,
}

impl Skip {
    /// The label value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Gone => "gone",
        }
    }
}

/// The registered handles.
#[derive(Clone)]
pub struct Metrics {
    passes: [Counter; 4],
    adjusted: Counter,
    refused: Counter,
    gone: Counter,
    last_success: Gauge,
    lease_held: Gauge,
    backoff: Gauge,
}

impl Metrics {
    /// Register every handle against the recorder in scope.
    pub fn register() -> Self {
        Self {
            passes: Outcome::ALL
                .map(|o| counter!("yadgar_heat_pass_total", "outcome" => o.label())),
            adjusted: counter!("yadgar_heat_adjusted_total"),
            refused: counter!("yadgar_heat_skipped_total", "reason" => Skip::Refused.label()),
            gone: counter!("yadgar_heat_skipped_total", "reason" => Skip::Gone.label()),
            last_success: gauge!("yadgar_heat_last_success_timestamp_seconds"),
            lease_held: gauge!("yadgar_heat_lease_held"),
            backoff: gauge!("yadgar_heat_backoff_seconds"),
        }
    }

    /// One pass ended with `outcome`.
    pub fn pass(&self, outcome: Outcome) {
        let index = Outcome::ALL.iter().position(|o| *o == outcome);
        if let Some(counter) = index.and_then(|i| self.passes.get(i)) {
            counter.increment(1);
        }
    }

    /// One `AdjustHeat` call was answered OK.
    pub fn adjusted(&self) {
        self.adjusted.increment(1);
    }

    /// One id was skipped.
    pub fn skipped(&self, why: Skip) {
        match why {
            Skip::Refused => self.refused.increment(1),
            Skip::Gone => self.gone.increment(1),
        }
    }

    /// A pass ended `ok` at `unix_seconds`.
    pub fn succeeded_at(&self, unix_seconds: f64) {
        self.last_success.set(unix_seconds);
    }

    /// Whether this replica holds the lease, as 1 or 0.
    pub fn lease_held(&self, held: bool) {
        self.lease_held.set(if held { 1.0 } else { 0.0 });
    }

    /// The wait before the next pass after `unavailable` or `misconfigured`
    /// passes, in seconds; TICK once a pass ended `ok` (#1269 item 2,
    /// ADR-1872, ADR-1876). A `lease_lost` pass leaves it unchanged.
    pub fn backoff(&self, wait: std::time::Duration) {
        self.backoff.set(wait.as_secs_f64());
    }
}

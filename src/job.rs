//! The job: the leased nightly `AdjustHeat` pass (stage H2,
//! `plans/the-background-modules.md`, "`heat`"; ADR-1720, ADR-1722 BGQ9,
//! ADR-1708).
//!
//! **ONE TICK.** Each tick takes or extends the lease, sets
//! `yadgar_heat_lease_held`, and, on the holder only, runs the pass when one
//! is due ([`crate::schedule::due`]). The holder keeps the lease across ticks,
//! so the other replica stays out until the holder stops renewing.
//!
//! **THE PASS.** It pages `ListHeatTargets`, `BATCH_SIZE` ids a page, and
//! sends one `AdjustHeat` per id: `decay` = `DECAY_FACTOR`, `delta` 0, the
//! `Scope` the page returned for that id, and the key
//! `heat:<id>:<UTC date YYYY-MM-DD>`. The date is read once, when the pass
//! starts. It renews the lease before each page after the first, and inside
//! a page once half of `LEASE_SECONDS` has passed since the last renew
//! (#1269 item 1, decided in H3: a page of slow calls must not outlast the
//! lease). It stops when a renew fails. Each call is one hop with the deadline
//! `MEMORY_REQUEST_TIMEOUT_SECONDS` (ADR-1019): sent as `grpc-timeout`, and
//! enforced here as well.
//!
//! **WHAT A STATUS DOES** (the plan's Failure semantics):
//!
//! | Status (`AdjustHeat`)                                          | Effect                       |
//! | -------------------------------------------------------------- | ---------------------------- |
//! | `FAILED_PRECONDITION` (a seeded refusal, ADR-1708)              | counted `refused`; goes on   |
//! | `NOT_FOUND`                                                    | counted `gone`; goes on      |
//! | `PERMISSION_DENIED`, `UNAUTHENTICATED`, `UNIMPLEMENTED`, `INVALID_ARGUMENT` | stops, `misconfigured` |
//! | anything else, a cut-off call, a transport failure             | stops, `unavailable`         |
//!
//! On `ListHeatTargets`, no code skips: the four misconfiguration codes stop
//! with `misconfigured`, every other with `unavailable`. No condition exits
//! the process.
//!
//! **NO LOG LINE OR SPAN FIELD CARRIES AN ID** (#1247). A status message can
//! echo an id, so a status is logged by its code alone.

use std::time::{Duration, SystemTime};

use tonic::transport::Channel;
use tonic::{Code, Status};

use crate::api::memory_service_client::MemoryServiceClient;
use crate::knobs::Knobs;
use crate::lease::Lease;
use crate::messages::yadgar::common::v1::{Idempotency, Scope};
use crate::messages::yadgar::memoryapi::v1::{
    AdjustHeatRequest, HeatTarget, ListHeatTargetsRequest, ListHeatTargetsResponse,
};
use crate::metrics::{Metrics, Outcome, Skip};
use crate::pacing::{Backoff, Pacer};
use crate::schedule::{self, unix_seconds, Clock, UtcDate, TICK};

/// The knobs the pass uses, read and checked at boot (H1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// `DECAY_FACTOR`: `AdjustHeat`'s `decay`.
    pub decay_factor: f64,
    /// `SCHEDULE_HOUR_UTC`: the hour from which a pass is due.
    pub schedule_hour_utc: u8,
    /// `BATCH_SIZE`: ids per enumeration page.
    pub batch_size: u32,
    /// `LEASE_SECONDS`: the TTL of each acquire and renew.
    pub lease_ttl: Duration,
    /// `MEMORY_REQUEST_TIMEOUT_SECONDS`: the deadline of each call.
    pub request_timeout: Duration,
}

impl Settings {
    /// The settings from heat's knobs and the request timeout.
    pub fn new(knobs: &Knobs, request_timeout: Duration) -> Self {
        Self {
            decay_factor: knobs.decay_factor(),
            schedule_hour_utc: knobs.schedule_hour_utc(),
            batch_size: knobs.batch_size(),
            lease_ttl: knobs.lease_ttl(),
            request_timeout,
        }
    }
}

/// What one tick did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// Another replica holds the lease; the store answered.
    NotHolder,
    /// The lease store did not answer, so this replica holds nothing.
    StoreDown,
    /// This replica holds the lease and no pass is due.
    NotDue,
    /// This replica holds the lease, a pass is due, and the wait after the
    /// last failed pass has not passed (#1269 item 2, ADR-1872).
    BackingOff,
    /// This replica ran a pass, which ended so.
    Ran(Outcome),
}

/// Why a pass stopped before its end.
enum Stop {
    Unavailable(Code),
    Misconfigured(Code),
    LeaseLost,
}

impl Stop {
    fn of(status: &Status) -> Self {
        match status.code() {
            Code::PermissionDenied
            | Code::Unauthenticated
            | Code::Unimplemented
            | Code::InvalidArgument => Self::Misconfigured(status.code()),
            code => Self::Unavailable(code),
        }
    }

    fn outcome(&self) -> Outcome {
        match self {
            Self::Unavailable(_) => Outcome::Unavailable,
            Self::Misconfigured(_) => Outcome::Misconfigured,
            Self::LeaseLost => Outcome::LeaseLost,
        }
    }
}

/// One replica's job.
pub struct Job<L, C> {
    client: MemoryServiceClient<Channel>,
    lease: L,
    clock: C,
    settings: Settings,
    metrics: Metrics,
    last_done: Option<UtcDate>,
    /// The wait after consecutive `unavailable` or `misconfigured` passes
    /// (ADR-1872, ADR-1876).
    backoff: Backoff,
    /// No pass starts before this time; `None` when no wait runs.
    retry_at: Option<SystemTime>,
    /// The text of the last `LeaseError` from `try_acquire`, `None` once the
    /// store answers. The rate-limited warn in `run` carries it (#1284).
    last_store_error: Option<String>,
}

impl<L: Lease, C: Clock> Job<L, C> {
    /// A job that calls `memory` on `channel`.
    pub fn new(channel: Channel, lease: L, clock: C, settings: Settings, metrics: Metrics) -> Self {
        metrics.lease_held(false);
        Self {
            client: MemoryServiceClient::new(channel),
            lease,
            clock,
            settings,
            metrics,
            last_done: None,
            backoff: Backoff::new(),
            retry_at: None,
            last_store_error: None,
        }
    }

    /// The UTC date of this replica's last completed pass.
    pub fn last_done(&self) -> Option<UtcDate> {
        self.last_done
    }

    /// Tick for ever: the binary's loop. The holder waits [`schedule::TICK`]
    /// between ticks; a replica that does not hold the lease waits only
    /// [`schedule::ACQUIRE_RETRY`], so it takes a released or lapsed lease
    /// within seconds (stage H3). When heat-db does not answer, the wait
    /// doubles up to [`schedule::TICK`] ([`crate::pacing`], #1272).
    ///
    /// **THE HANDLES ARE REGISTERED AGAIN BEFORE EACH TICK**, against the
    /// global recorder. The binary installs its exporter after it spawns this
    /// loop (`boot::serve_until_drained`), and a handle registered before
    /// there is a recorder reports to nobody for ever. A registry lookup per
    /// tick costs nothing at one tick in 20 s. The tests call [`Job::tick`]
    /// and keep their own recorder's handles.
    pub async fn run(mut self) {
        let mut pacer = Pacer::new();
        loop {
            self.metrics = Metrics::register();
            // The pacer holds the cadence rules (see `pacing`): after a pass
            // that ended `ok` the next tick comes soon, a failed pass keeps
            // `TICK` and `tick` holds the pass back (#1269 item 2), and a failing store backs off (#1272).
            let tick = self.tick().await;
            let pause = pacer.after(tick);
            if pause.warn {
                tracing::warn!(
                    error = self.last_store_error.as_deref().unwrap_or("unknown"),
                    retry_in_seconds = pause.delay.as_secs(),
                    "the lease store did not answer; no pass this tick"
                );
            }
            tokio::time::sleep(pause.delay).await;
        }
    }

    /// One tick: take or keep the lease, and run the pass if it is due.
    pub async fn tick(&mut self) -> Tick {
        let held = match self.lease.try_acquire(self.settings.lease_ttl).await {
            Ok(held) => {
                self.last_store_error = None;
                held
            }
            Err(e) => {
                // The loop logs the warn, rate-limited (`pacing`), with this
                // text (#1284).
                tracing::debug!(error = %e, "the lease store did not answer");
                self.last_store_error = Some(e.to_string());
                self.metrics.lease_held(false);
                return Tick::StoreDown;
            }
        };
        self.metrics.lease_held(held);
        if !held {
            return Tick::NotHolder;
        }
        let now = self.clock.now();
        let Some(date) = schedule::due(now, self.settings.schedule_hour_utc, self.last_done) else {
            return Tick::NotDue;
        };
        // The lease was kept above; only the pass waits (ADR-1872).
        if self.retry_at.is_some_and(|at| now < at) {
            return Tick::BackingOff;
        }
        let outcome = match self.pass(date).await {
            Ok(()) => {
                self.last_done = Some(date);
                self.metrics.succeeded_at(unix_seconds(self.clock.now()));
                self.pass_ok();
                Outcome::Ok
            }
            Err(stop) => {
                if matches!(stop, Stop::LeaseLost) {
                    self.metrics.lease_held(false);
                }
                log_stop(&stop);
                if matches!(stop, Stop::Unavailable(_) | Stop::Misconfigured(_)) {
                    self.pass_failed();
                }
                stop.outcome()
            }
        };
        self.metrics.pass(outcome);
        tracing::info!(outcome = outcome.label(), %date, "the heat pass ended");
        Tick::Ran(outcome)
    }

    /// A pass ended `unavailable` or `misconfigured`: the next pass waits twice
    /// as long as the last wait, from [`TICK`] up to one hour (ADR-1872,
    /// ADR-1876). A `lease_lost` pass does not come here and keeps the tick.
    fn pass_failed(&mut self) {
        let wait = self.backoff.failed();
        self.retry_at = Some(self.clock.now() + wait);
        self.metrics.backoff(wait);
        tracing::warn!(
            backoff_seconds = wait.as_secs(),
            "the heat pass failed; the next pass waits"
        );
    }

    /// A pass ended `ok`: the wait starts over at [`TICK`].
    fn pass_ok(&mut self) {
        self.retry_at = None;
        if self.backoff.reset() {
            self.metrics.backoff(TICK);
            tracing::info!(
                backoff_seconds = TICK.as_secs(),
                "the heat pass ended ok; the wait is back to one tick"
            );
        }
    }

    /// The pass for `date`: every page, every id.
    async fn pass(&mut self, date: UtcDate) -> Result<(), Stop> {
        let mut page_token = String::new();
        let mut first = true;
        // The tick that started this pass has just taken or extended the lease.
        let mut renewed_at = self.clock.now();
        loop {
            if !first {
                self.keep(&mut renewed_at).await?;
            }
            first = false;
            let page = self.page(&page_token).await?;
            for target in page.targets {
                if self.half_ttl_since(renewed_at) {
                    self.keep(&mut renewed_at).await?;
                }
                self.adjust(target, date).await?;
            }
            if page.next_page_token.is_empty() {
                return Ok(());
            }
            page_token = page.next_page_token;
        }
    }

    /// Whether half of `LEASE_SECONDS` has passed since `renewed_at`.
    fn half_ttl_since(&self, renewed_at: SystemTime) -> bool {
        let since = self
            .clock
            .now()
            .duration_since(renewed_at)
            .unwrap_or_default();
        since >= self.settings.lease_ttl / 2
    }

    /// Renew the lease, or stop the pass as `lease_lost`.
    async fn keep(&self, renewed_at: &mut SystemTime) -> Result<(), Stop> {
        if !self.renewed().await {
            return Err(Stop::LeaseLost);
        }
        *renewed_at = self.clock.now();
        Ok(())
    }

    async fn renewed(&self) -> bool {
        match self.lease.renew(self.settings.lease_ttl).await {
            Ok(renewed) => renewed,
            Err(e) => {
                tracing::warn!(error = %e, "the lease store did not answer a renew");
                false
            }
        }
    }

    /// One enumeration page.
    async fn page(&mut self, page_token: &str) -> Result<ListHeatTargetsResponse, Stop> {
        let request = ListHeatTargetsRequest {
            // Telemetry only; it gives no reach (memoryapi).
            scope: Some(Scope::default()),
            page_size: i32::try_from(self.settings.batch_size).unwrap_or(i32::MAX),
            page_token: page_token.to_owned(),
        };
        let deadline = self.settings.request_timeout;
        let mut request = tonic::Request::new(request);
        request.set_timeout(deadline);
        let call = self.client.list_heat_targets(request);
        match tokio::time::timeout(deadline, call).await {
            Ok(Ok(response)) => Ok(response.into_inner()),
            Ok(Err(status)) => Err(Stop::of(&status)),
            Err(_) => Err(Stop::Unavailable(Code::DeadlineExceeded)),
        }
    }

    /// One `AdjustHeat` call. A refusal or a gone id is counted and the pass
    /// goes on; anything else that is not OK stops it.
    async fn adjust(&mut self, target: HeatTarget, date: UtcDate) -> Result<(), Stop> {
        let key = format!("heat:{}:{date}", target.id);
        let request = AdjustHeatRequest {
            idempotency: Some(Idempotency { key }),
            scope: target.scope,
            id: target.id,
            decay: self.settings.decay_factor,
            delta: 0.0,
        };
        let deadline = self.settings.request_timeout;
        let mut request = tonic::Request::new(request);
        request.set_timeout(deadline);
        let call = self.client.adjust_heat(request);
        let status = match tokio::time::timeout(deadline, call).await {
            Ok(Ok(_)) => {
                self.metrics.adjusted();
                return Ok(());
            }
            Ok(Err(status)) => status,
            Err(_) => return Err(Stop::Unavailable(Code::DeadlineExceeded)),
        };
        match status.code() {
            Code::FailedPrecondition => self.metrics.skipped(Skip::Refused),
            Code::NotFound => self.metrics.skipped(Skip::Gone),
            _ => return Err(Stop::of(&status)),
        }
        Ok(())
    }
}

/// Log why a pass stopped, by the status code alone: a status message can
/// echo an id (#1247).
fn log_stop(stop: &Stop) {
    match stop {
        Stop::Unavailable(code) => tracing::warn!(
            code = ?code,
            "the heat pass stopped: memory is unavailable; the next pass waits (ADR-1872)"
        ),
        Stop::Misconfigured(code) => tracing::error!(
            code = ?code,
            "the heat pass stopped: memory refuses heat's calls; check heat-caller and the \
             memory release"
        ),
        Stop::LeaseLost => {
            tracing::warn!("the heat pass stopped: the lease was not renewed");
        }
    }
}

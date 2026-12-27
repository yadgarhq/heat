//! `heat`: the nightly memory heat decay (ADR-1720, ADR-1722).
//!
//! Stage H1 of `plans/the-background-modules.md` (yaadgaar #1040): the boot,
//! the knobs and the gRPC health service. Stage H2 (yaadgaar #1042) spawns the
//! job beside the server; the lease store is H3.
//!
//! **THE ORDER OF BOOT.** Every read happens before anything listens, so a
//! misconfigured deployment refuses its boot, naming the knob, and never opens
//! a socket:
//!
//! 1. the listener's transport and protocol limits (`LISTEN_*`);
//! 2. heat's own knobs, the plan's Knobs table ([`yadgar_heat::knobs`]);
//! 3. the transport to `memory` (`MEMORY_TLS_*`), and the `heat-caller` check
//!    of the client leaf ([`yadgar_heat::upstream::check_caller`]);
//! 4. `MEMORY_REQUEST_TIMEOUT_SECONDS`, the seventh knob of the table;
//! 5. the lease store's knobs (`HEAT_DB_*`, stage H3), and the `heat-caller`
//!    check of the leaf heat presents to `heat-db`;
//! 6. the mounted `shared.yaml` and the watch set (ADR-0523);
//! 7. the lazy dials to `memory` and `heat-db` (ADR-0532).
//!
//! **SIGTERM RELEASES THE LEASE (H3).** After the drain, the job is stopped and
//! awaited, and then the lease is released, so the other replica takes it at
//! its next try instead of after `LEASE_SECONDS`. A rotation exit releases it
//! the same way: the process ends either way.
//!
//! **heat DOES NOT WAIT FOR `memory` OR `heat-db`.** The dial is lazy: the name is seeded
//! into the balancer and a failure moves to the call. A restart cannot change
//! a missing or wrong certificate, so those refuse the boot. A `memory` that
//! has not appeared yet is transient, so it does not (D69).

use std::sync::Arc;
use std::time::Duration;

use yadgar_heat::job::{Job, Settings};
use yadgar_heat::knobs::Knobs;
use yadgar_heat::lease::db::{Configured, HeatDbLease};
use yadgar_heat::lease::Lease;
use yadgar_heat::metrics::Metrics;
use yadgar_heat::schedule::SystemClock;
use yadgar_heat::upstream::{self, UpstreamTls, MEMORY};
use yadgar_heat::{knobs, lease, rotate, serve};

/// Boot steps that would not fit here: logging, and serving until drained.
mod boot;

/// One configuration knob, read from its ONE source, with no compiled-in
/// default behind it (ADR-0569).
///
/// AN EMPTY VALUE REFUSES TOO, and with its own message: Helm renders an unset
/// value as `""`, so the empty case is what a nulled chart value produces.
fn env_required(key: &str) -> Result<String, String> {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) => Err(format!(
            "{key} is set but EMPTY. It has no compiled-in default (ADR-0569), so there is \
             nothing to fall back to. The chart renders it; a values override that nulls it \
             produces exactly this."
        )),
        Err(_) => Err(format!(
            "{key} is NOT SET. It has no compiled-in default (ADR-0569): this process reads \
             it from the environment alone and refuses to start rather than invent a value. \
             The chart renders it."
        )),
    }
}

/// A refusal flattened through the estate's one error-chain walker (ledger
/// 733, ledger 740, ADR-0591). `tonic::transport::Error`'s whole `Display` is
/// "transport error"; the reason sits one `source()` hop below it.
fn refusal(error: &dyn std::error::Error) -> String {
    yadgar_telemetry::diagnose::chain(error)
}

/// The process entry point: run heat, and print a refusal as its SENTENCE.
///
/// **NOT `main() -> Result`** (ledger 1258): Rust prints an `Err` from `main`
/// with Debug, quoted and escaped. A refusal exits 1; a drain after SIGTERM or
/// after a rotation exits 0.
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    boot::install_logging();

    // FIRST, before a socket of any kind is opened: the identity heat serves
    // with is read and checked, so a bad mount exits now. `serve::builder` is
    // the only server construction in this binary.
    let tls = serve::from_env().map_err(|e| refusal(&e))?;
    // ADR-1006: the `LISTEN_*` protocol limits, required with no default.
    let limits = serve::limits_from_env().map_err(|e| refusal(&e))?;
    let server = serve::builder(tls.as_ref(), &limits).map_err(|e| refusal(&e))?;

    // THE PLAN'S KNOBS TABLE (H1). Each refusal names the variable and the
    // chart value. The job (H2) uses them; H3 adds the lease store.
    let knobs = knobs::from_env().map_err(|e| e.to_string())?;

    // REQUIRED, NO DEFAULT (ADR-0845). With TLS on, heat presents the
    // `heat-caller` leaf and no other (ADR-1834): a leaf that names another
    // caller, or none, refuses the boot here.
    let memory_tls = UpstreamTls::from_env(MEMORY).map_err(|e| e.to_string())?;
    if let Some(memory_tls) = &memory_tls {
        upstream::check_caller(memory_tls).map_err(|e| e.to_string())?;
    }

    // NO COMPILED-IN DEFAULT (ADR-0569, ADR-0925 Q-C1): 14 to 59 seconds,
    // yadgar-dial's bound, naming `memory.requestTimeoutSeconds`.
    let request_timeout = upstream::request_timeout_from_env().map_err(|e| e.to_string())?;

    // THE LEASE STORE (H3). `HEAT_DB_ENABLED` is "1" or "0", with no
    // default (ADR-0845). With "1" heat presents the `heat-caller` leaf to
    // heat-db too, which admits no other caller (stage HD).
    let heat_db = lease::db::from_env().map_err(|e| e.to_string())?;
    let heat_db_tls = match &heat_db {
        Configured::On(settings) => settings.tls.clone(),
        Configured::Off => None,
    };
    if let Some(heat_db_tls) = &heat_db_tls {
        upstream::check_caller(heat_db_tls).map_err(|e| e.to_string())?;
    }

    // The mounted `shared.yaml` (ADR-0569, ADR-0570) and the watch set, built
    // from what boot just read and before the dial (ADR-0523). The client
    // leaves and their keys are members: a rotated leaf restarts the pod.
    let config = rotate::Configuration::mounted();
    let watch_inputs = rotate::watch_set(
        tls.as_ref(),
        memory_tls.as_ref(),
        heat_db_tls.as_ref(),
        &config,
    );
    let schedule = config.schedule().map_err(|e| e.to_string())?;

    let channel = upstream::connect(
        knobs.memory_host(),
        knobs.memory_port(),
        memory_tls.as_ref(),
        request_timeout,
    )
    .await
    .map_err(|e| refusal(&e))?;
    tracing::info!(
        reresolve_secs = yadgar_dial::reresolve_interval().as_secs(),
        tls = memory_tls.is_some(),
        request_timeout_secs = request_timeout.as_secs(),
        decay_factor = knobs.decay_factor(),
        schedule_hour_utc = knobs.schedule_hour_utc(),
        batch_size = knobs.batch_size(),
        lease_ttl_secs = knobs.lease_ttl().as_secs(),
        heat_db = matches!(heat_db, Configured::On(_)),
        "heat's channel to memory is built"
    );

    // THE JOB (H2), on its own task beside the server, holding the heat-db
    // lease (H3). With `HEAT_DB_ENABLED` "0" it holds `Unconfigured`, which
    // never acquires: `yadgar_heat_lease_held` reads 0 and no call is sent.
    // Two replicas that each granted themselves a lease would both act. A
    // pass cut off mid-page replays on the next holder's run (the per-night
    // keys). The holder name is never logged (#1247).
    let held = match &heat_db {
        Configured::On(settings) => Some(Arc::new(
            HeatDbLease::connect(settings)
                .await
                .map_err(|e| refusal(&e))?,
        )),
        Configured::Off => {
            tracing::warn!("HEAT_DB_ENABLED is \"0\": heat has no lease store and never acts");
            None
        }
    };
    let job = match &held {
        Some(lease) => spawn_job(&channel, Arc::clone(lease), &knobs, request_timeout),
        None => spawn_job(&channel, lease::Unconfigured, &knobs, request_timeout),
    };

    let served = boot::serve_until_drained(server, tls, channel, watch_inputs, schedule).await;

    // STOPPED AND AWAITED BEFORE THE RELEASE. A tick still in flight could
    // otherwise take the lease again after it was given up.
    job.abort();
    let _ = job.await;
    if let Some(lease) = held {
        release(lease.as_ref()).await;
    }
    served
}

/// The job (H2), spawned with `lease`.
fn spawn_job<L: Lease>(
    channel: &tonic::transport::Channel,
    lease: L,
    knobs: &Knobs,
    request_timeout: Duration,
) -> tokio::task::JoinHandle<()> {
    let job = Job::new(
        channel.clone(),
        lease,
        SystemClock,
        Settings::new(knobs, request_timeout),
        Metrics::register(),
    );
    tokio::spawn(job.run())
}

/// Give the lease up on the way out. Each call to heat-db has its deadline, so
/// this is bounded. A failure is logged by its code alone (#1247): the lease
/// then lapses after `LEASE_SECONDS`.
async fn release(lease: &impl Lease) {
    match lease.release().await {
        Ok(()) => tracing::info!("the lease is released"),
        Err(e) => tracing::warn!(error = %e, "the lease could not be released; it lapses"),
    }
}

#[cfg(test)]
mod tests {
    use super::env_required;

    // Each test owns a UNIQUE key: `std::env` is process-global.

    #[test]
    fn a_set_value_is_returned_verbatim() {
        std::env::set_var("YADGAR_HEAT_TEST_REQUIRED_PRESENT", "0.0.0.0:8080");
        assert_eq!(
            env_required("YADGAR_HEAT_TEST_REQUIRED_PRESENT").as_deref(),
            Ok("0.0.0.0:8080")
        );
    }

    #[test]
    fn an_absent_and_an_empty_knob_refuse_with_different_messages() {
        std::env::remove_var("YADGAR_HEAT_TEST_REQUIRED_ABSENT");
        std::env::set_var("YADGAR_HEAT_TEST_REQUIRED_EMPTY", "");
        let absent = env_required("YADGAR_HEAT_TEST_REQUIRED_ABSENT").unwrap_err();
        let empty = env_required("YADGAR_HEAT_TEST_REQUIRED_EMPTY").unwrap_err();
        assert!(
            absent.contains("YADGAR_HEAT_TEST_REQUIRED_ABSENT"),
            "got: {absent}"
        );
        assert!(absent.contains("NOT SET"), "got: {absent}");
        assert!(empty.contains("set but EMPTY"), "got: {empty}");
    }
}

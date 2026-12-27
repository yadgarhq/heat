//! The `heat-db` client: the [`Lease`] trait against heat's own lease store
//! (stage H3, `plans/the-background-modules.md`; OR2 (a), ADR-1842).
//!
//! **ONE ROW, THREE VERBS.** `heat-db` holds one `heat_lease` row and serves
//! `AcquireLease`, `RenewLease` and `ReleaseLease` (`yadgar/heatdb/v1`, stage
//! HD). heat-db's clock sets the expiry; heat sends only its holder name and
//! the TTL. The trait maps onto the verbs one to one:
//!
//! | Trait         | Verb           | OK       | `FAILED_PRECONDITION` | Any other code    |
//! | ------------- | -------------- | -------- | --------------------- | ----------------- |
//! | `try_acquire` | `AcquireLease` | `true`   | `false` (another has it) | `LeaseError`   |
//! | `renew`       | `RenewLease`   | `true`   | `false` (lost)        | `LeaseError`      |
//! | `release`     | `ReleaseLease` | `Ok`     | `Ok` (not ours)       | `LeaseError`      |
//!
//! The job treats a `LeaseError` as "not held" (H2), so an unreachable heat-db
//! sends no `AdjustHeat` call.
//!
//! **A DEADLINE ON EACH CALL** (ADR-1019): `HEAT_DB_REQUEST_TIMEOUT_SECONDS`,
//! sent as `grpc-timeout` and enforced here as well, as the job does for
//! `memory`.
//!
//! **NO HOLDER NAME IN ANY LOG LINE OR ERROR** (#1247). A `LeaseError` carries
//! the gRPC code and nothing else: a status message can echo the request.
//! [`Holder`]'s `Debug` hides the name.
//!
//! **THE COMPLETED DATE IS NOT SENT** (#1211 item 3, decided in H3). Release
//! sends an empty `completed_date`, so the stored date does not change, and
//! heat does not read `last_completed_date`. A takeover replays the night,
//! which the per-night keys make harmless.

use std::fmt;
use std::time::Duration;

use tonic::transport::Channel;
use tonic::{Code, Status};

use super::{Lease, LeaseError};
use crate::heatdb_api::heat_db_service_client::HeatDbServiceClient;
use crate::knobs::KnobError;
use crate::messages::yadgar::heatdb::v1::{
    AcquireLeaseRequest, ReleaseLeaseRequest, RenewLeaseRequest,
};
use crate::upstream::{self, TlsConfigError, UpstreamTls, HEAT_DB};

/// The switch: "1" dials heat-db, "0" runs with [`super::Unconfigured`].
pub const ENABLED: &str = "HEAT_DB_ENABLED";
/// The name heat-db is dialled at.
pub const HOST: &str = "HEAT_DB_HOST";
/// The port heat-db serves on.
pub const PORT: &str = "HEAT_DB_PORT";
/// This replica's holder name: one stable name per replica, the pod name.
pub const HOLDER: &str = "HEAT_DB_HOLDER";
/// The deadline of each call to heat-db.
pub const REQUEST_TIMEOUT: &str = "HEAT_DB_REQUEST_TIMEOUT_SECONDS";

/// The longest holder name heat-db accepts, in bytes (`heatdb/v1`).
pub const HOLDER_MAX_BYTES: usize = 128;

/// Why the heat-db knobs cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A knob is unset, empty or out of range.
    #[error(transparent)]
    Knob(#[from] KnobError),

    /// The holder name is longer than heat-db accepts. The name itself is not
    /// printed (#1247).
    #[error(
        "HEAT_DB_HOLDER is {0} bytes long, and heat-db accepts 1 to 128 bytes. The chart \
         renders it from the pod name."
    )]
    HolderTooLong(usize),

    /// The request timeout is unset or outside yadgar-dial's bound.
    #[error(transparent)]
    Timeout(#[from] yadgar_dial::RequestTimeoutError),

    /// The transport to heat-db is misconfigured.
    #[error(transparent)]
    Tls(#[from] TlsConfigError),
}

/// A holder name, checked at boot. Its `Debug` hides the name (#1247).
#[derive(Clone, PartialEq, Eq)]
pub struct Holder(String);

impl Holder {
    /// The name, for the requests only.
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Holder(..)")
    }
}

/// How heat reaches heat-db, read and checked at boot.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// `HEAT_DB_HOST`.
    pub host: String,
    /// `HEAT_DB_PORT`.
    pub port: u16,
    /// `HEAT_DB_HOLDER`.
    pub holder: Holder,
    /// `HEAT_DB_REQUEST_TIMEOUT_SECONDS`.
    pub request_timeout: Duration,
    /// `HEAT_DB_TLS_*`; `None` when `HEAT_DB_TLS_ENABLED` is "0".
    pub tls: Option<UpstreamTls>,
}

/// What `HEAT_DB_ENABLED` decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Configured {
    /// "0": no lease store. heat never acts.
    Off,
    /// "1": heat-db, reached so.
    On(Settings),
}

/// The heat-db knobs from the process environment.
pub fn from_env() -> Result<Configured, ConfigError> {
    from_lookup(|key| std::env::var(key).ok())
}

/// The same decision, over an injected lookup.
///
/// **NO COMPILED-IN DEFAULT (ADR-0569, ADR-0845).** `HEAT_DB_ENABLED` must be
/// exactly "1" or "0". With "0" no other heat-db knob is read. With "1" every
/// one is required, and each refusal names the variable and its chart value.
pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Configured, ConfigError> {
    let read = |env: &'static str, chart: &'static str| -> Result<String, KnobError> {
        match lookup(env) {
            None => Err(KnobError::Unset { env, chart }),
            Some(v) if v.trim().is_empty() => Err(KnobError::Empty { env, chart }),
            Some(v) => Ok(v.trim().to_string()),
        }
    };

    match read(ENABLED, "heatDb.enabled")?.as_str() {
        "0" => return Ok(Configured::Off),
        "1" => {}
        other => {
            return Err(KnobError::OutOfRange {
                env: ENABLED,
                chart: "heatDb.enabled",
                value: other.to_string(),
                range: "\"1\" (dial heat-db) or \"0\" (no lease store; heat never acts)",
            }
            .into())
        }
    }

    let host = read(HOST, "heatDb.host")?;
    let port_text = read(PORT, "heatDb.port")?;
    let port = match port_text.parse::<u16>() {
        Ok(p) if p > 0 => p,
        _ => {
            return Err(KnobError::OutOfRange {
                env: PORT,
                chart: "heatDb.port",
                value: port_text,
                range: "an integer from 1 to 65535",
            }
            .into())
        }
    };
    let holder = read(HOLDER, "the pod name")?;
    if holder.len() > HOLDER_MAX_BYTES {
        return Err(ConfigError::HolderTooLong(holder.len()));
    }
    let request_timeout = yadgar_dial::request_timeout_from_lookup(
        &lookup,
        REQUEST_TIMEOUT,
        "heatDb.requestTimeoutSeconds",
    )?;
    let tls = UpstreamTls::from_lookup(HEAT_DB, &lookup)?;

    Ok(Configured::On(Settings {
        host,
        port,
        holder: Holder(holder),
        request_timeout,
        tls,
    }))
}

/// The lease, held in heat-db's `heat_lease` row.
#[derive(Clone, Debug)]
pub struct HeatDbLease {
    client: HeatDbServiceClient<Channel>,
    holder: Holder,
    deadline: Duration,
}

impl HeatDbLease {
    /// The lease over `channel`, for `holder`, with `deadline` on each call.
    pub fn new(channel: Channel, holder: Holder, deadline: Duration) -> Self {
        Self {
            client: HeatDbServiceClient::new(channel),
            holder,
            deadline,
        }
    }

    /// Dial heat-db lazily (ADR-0532), as heat dials `memory`.
    pub async fn connect(settings: &Settings) -> Result<Self, yadgar_dial::BalanceError> {
        let channel = upstream::connect(
            &settings.host,
            settings.port,
            settings.tls.as_ref(),
            settings.request_timeout,
        )
        .await?;
        Ok(Self::new(
            channel,
            settings.holder.clone(),
            settings.request_timeout,
        ))
    }

    fn ttl_seconds(ttl: Duration) -> i32 {
        i32::try_from(ttl.as_secs()).unwrap_or(i32::MAX)
    }

    fn request<T>(&self, message: T) -> tonic::Request<T> {
        let mut request = tonic::Request::new(message);
        request.set_timeout(self.deadline);
        request
    }

    /// Run one call under the deadline. `Ok(Err(status))` is heat-db's answer.
    async fn bounded<T>(
        &self,
        call: impl std::future::Future<Output = Result<tonic::Response<T>, Status>>,
    ) -> Result<Result<T, Status>, LeaseError> {
        match tokio::time::timeout(self.deadline, call).await {
            Ok(answer) => Ok(answer.map(tonic::Response::into_inner)),
            Err(_) => Err(LeaseError(format!(
                "heat-db did not answer within {} s",
                self.deadline.as_secs()
            ))),
        }
    }
}

/// A code that is neither OK nor `FAILED_PRECONDITION`, by its code alone: a
/// status message can echo the holder name (#1247).
fn store_error(status: &Status) -> LeaseError {
    LeaseError(format!("heat-db answered {:?}", status.code()))
}

/// `true` on OK, `false` on `FAILED_PRECONDITION`, an error otherwise.
fn granted<T>(answer: Result<T, Status>) -> Result<bool, LeaseError> {
    match answer {
        Ok(_) => Ok(true),
        Err(status) if status.code() == Code::FailedPrecondition => Ok(false),
        Err(status) => Err(store_error(&status)),
    }
}

impl Lease for HeatDbLease {
    async fn try_acquire(&self, ttl: Duration) -> Result<bool, LeaseError> {
        let request = self.request(AcquireLeaseRequest {
            holder: self.holder.as_str().to_owned(),
            ttl_seconds: Self::ttl_seconds(ttl),
        });
        let mut client = self.client.clone();
        granted(self.bounded(client.acquire_lease(request)).await?)
    }

    async fn renew(&self, ttl: Duration) -> Result<bool, LeaseError> {
        let request = self.request(RenewLeaseRequest {
            holder: self.holder.as_str().to_owned(),
            ttl_seconds: Self::ttl_seconds(ttl),
        });
        let mut client = self.client.clone();
        granted(self.bounded(client.renew_lease(request)).await?)
    }

    async fn release(&self) -> Result<(), LeaseError> {
        let request = self.request(ReleaseLeaseRequest {
            holder: self.holder.as_str().to_owned(),
            // #1211 item 3: heat reports no completed date (module doc).
            completed_date: String::new(),
        });
        let mut client = self.client.clone();
        // FAILED_PRECONDITION: another holder has the row, so there is
        // nothing of ours to give up.
        granted(self.bounded(client.release_lease(request)).await?).map(|_| ())
    }
}

#[cfg(test)]
mod tests;

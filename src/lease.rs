//! The single-runner lease (ADR-1722 BGQ9): the `Lease` trait the job is
//! written against (stage H2, `plans/the-background-modules.md`, "`heat`").
//!
//! "A single-runner lease row in its own store makes one replica act." The
//! store is `heat-db` (OR2 (a)); its client is stage H3. H2 writes the job
//! against this trait only and tests it with an in-memory double that the
//! tests carry (`tests/support/lease.rs`), so no double ships in the binary.
//!
//! **EACH CALL CARRIES THE TTL.** A holder keeps the lease only while it
//! renews within `LEASE_SECONDS`. An implementation knows its own holder
//! identity; the trait does not pass one.
//!
//! Stage H3 adds [`db::HeatDbLease`], the `heat-db` client. The binary uses it
//! when `HEAT_DB_ENABLED` is "1". With "0" it uses [`Unconfigured`], which
//! never acquires. heat then reports `yadgar_heat_lease_held` 0 and sends no
//! call: with two replicas and no shared store, a lease that each replica
//! granted itself would make both act.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

pub mod db;

/// The lease store could not answer.
#[derive(Debug, thiserror::Error)]
#[error("the lease store could not answer: {0}")]
pub struct LeaseError(pub String);

/// A single-runner lease with a time to live.
pub trait Lease: Send + Sync + 'static {
    /// Take the lease for `ttl` if it is free, lapsed, or already this
    /// holder's (which extends it). `Ok(false)` when another holder has it.
    fn try_acquire(&self, ttl: Duration) -> impl Future<Output = Result<bool, LeaseError>> + Send;

    /// Extend this holder's lease by `ttl`. `Ok(false)` when this holder no
    /// longer has it.
    fn renew(&self, ttl: Duration) -> impl Future<Output = Result<bool, LeaseError>> + Send;

    /// Give the lease up, if this holder has it.
    fn release(&self) -> impl Future<Output = Result<(), LeaseError>> + Send;
}

/// A shared lease is the same lease. The binary keeps one handle and gives the
/// job another, so that it can release the lease on SIGTERM after the job has
/// stopped (stage H3).
impl<L: Lease> Lease for Arc<L> {
    fn try_acquire(&self, ttl: Duration) -> impl Future<Output = Result<bool, LeaseError>> + Send {
        (**self).try_acquire(ttl)
    }

    fn renew(&self, ttl: Duration) -> impl Future<Output = Result<bool, LeaseError>> + Send {
        (**self).renew(ttl)
    }

    fn release(&self) -> impl Future<Output = Result<(), LeaseError>> + Send {
        (**self).release()
    }
}

/// The lease of a binary with no lease store (`HEAT_DB_ENABLED` "0"): it
/// never acquires, so no pass runs.
#[derive(Clone, Copy, Debug, Default)]
pub struct Unconfigured;

impl Lease for Unconfigured {
    async fn try_acquire(&self, _ttl: Duration) -> Result<bool, LeaseError> {
        Ok(false)
    }

    async fn renew(&self, _ttl: Duration) -> Result<bool, LeaseError> {
        Ok(false)
    }

    async fn release(&self) -> Result<(), LeaseError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unconfigured_never_acquires_or_renews() {
        let ttl = Duration::from_secs(120);
        assert!(!Unconfigured.try_acquire(ttl).await.unwrap());
        assert!(!Unconfigured.renew(ttl).await.unwrap());
        Unconfigured.release().await.unwrap();
    }
}

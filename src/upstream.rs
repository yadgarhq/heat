//! Connecting to `memory`, this module's twin.
//!
//! Kept separate from [`yadgar_dial`] deliberately: the crate is the generic
//! channel-balancing mechanism (D23) — it knows about `SocketAddr`s and DNS, and
//! nothing about which module it is balancing for. This is the thin,
//! module-specific wiring on top: `memory`'s env-configured host, port and
//! transport, named the way `main.rs` expects.
//!
//! # TLS
//!
//! **NO COMPILED-IN DEFAULT (ADR-0845).** `MEMORY_TLS_ENABLED` must be exactly
//! "1" or "0"; absent, empty or any other value refuses the boot rather than
//! guessing cleartext. This used to be opt-in — anything but "1" dialled in
//! cleartext — until ADR-0845 found that an unset variable and a typo both
//! silently meant the same thing. The CUT-OVER ITSELF is still a separate,
//! revertible choice: writing "0" is what reverts it.
//!
//! **Configuration is file paths and a flag, never an issuer-specific resource**
//! (D80). A CA bundle on disk is written by cert-manager in the reference
//! deployment and by a hand-assembled Secret anywhere else, and neither this
//! module nor [`yadgar_dial`] can tell the difference — which is the point.
//!
//! # Mutual TLS
//!
//! **The transport above is one direction; this is the other.** The CA bundle
//! authenticates the upstream to this service. A client certificate
//! authenticates THIS SERVICE to the upstream — ADR-0516, which chose mutual TLS
//! over a NetworkPolicy because a control the CNI enforces protects an EKS
//! deployment and protects nothing on kind (D80).
//!
//! **THAT PREMISE IS WITHDRAWN — ADR-0688 (2026-09-14).** `kindest/kindnetd:
//! v20260528-9350166c` runs the kube-network-policies controller and logs
//! `Policy engine is ready`; enforcement was measured live in the `yadgar`
//! namespace on 2026-09-12. A NetworkPolicy protects this hop on kind too.
//! ADR-0594, as amended by ADR-0686, ranks mutual TLS and an ingress
//! NetworkPolicy as EQUAL controls — but only on a hop where both sides hold a
//! leaf this deployment issued AND verifies. The server side is lifted into
//! `yadgar-lifecycle`'s `ServerTls` (B-U4, ADR-0846), whose `client_ca_root`
//! verifies a caller's certificate. `memory` verifies the one this module
//! presents once its own B-U5 adoption lands AND its `tls.clientAuth` is
//! `required` (`off` checks nothing; `optional` accepts a caller presenting
//! none). Until then the NetworkPolicy is the only ENFORCED control on this
//! hop; the certificate stays load-bearing for availability, per the rest of
//! this section, from then on.
//!
//! **heat ALWAYS PRESENTS ITS LEAF WHEN TLS IS ON (H1).** In `task` and
//! `write` the client certificate is a separate lever, unset by default. heat
//! differs: `memory` admits exactly one client leaf on the verbs heat calls,
//! `heat-caller` (ADR-1834, memory M15 and M27), and refuses every other caller,
//! no leaf included. A heat that dials with no leaf, or with another one, can
//! do nothing. So with `MEMORY_TLS_ENABLED` "1", heat refuses the boot unless
//! `MEMORY_TLS_CLIENT_CERT_FILE` and `MEMORY_TLS_CLIENT_KEY_FILE` are both set,
//! and [`check_caller`] refuses a leaf whose common name is not [`HEAT_CALLER`].
//! "0" stays the explicit, revertible cleartext state (ADR-0845).
//!
//! **AND IT IS A DIFFERENT CERTIFICATE FROM THE ONE THIS SERVICE SERVES.** The
//! serving leaf is issued for `server auth`, the client leaf for `client auth`,
//! and a peer that trusts the issuer still refuses a leaf naming the wrong
//! purpose. One authority issues both.
//!
//! **THE CLIENT CERTIFICATE IS LOAD-BEARING FOR AVAILABILITY**, which the
//! serving one is not in the same way. ADR-0516 says it plainly: an expired
//! client certificate STOPS this hop rather than weakening it. That is why both
//! files join [`crate::rotate`]'s watch set in the same change that mounts them
//! — a process that reads them once and never again works perfectly until the
//! leaf expires, and then fails hard with nothing having warned.
//!
//! **memory CHECKS THE NAME IN THE CERTIFICATE (ADR-1834).** heat checks the
//! same name on its own side, at boot, so a wrong leaf refuses the boot with
//! the knob named instead of failing every call with `PERMISSION_DENIED`.
//!
//! **A misconfiguration is an error, never a downgrade.** Asking for TLS without
//! naming a CA bundle fails here; a bundle that cannot be read, cannot be
//! decoded, or holds no certificate fails inside `yadgar_dial::connect_tls`.
//! `main` surfaces both before the listener binds. Nothing falls back to
//! cleartext, and nothing falls back to the platform trust store.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tonic::transport::Channel;

use yadgar_dial::{BalanceError, RequestTimeoutError, TlsOptions};

/// The environment variables one upstream's transport is configured from.
///
/// Built from a PREFIX rather than written out five times, so the naming stays
/// mechanical: `<PREFIX>_TLS_ENABLED`, `<PREFIX>_TLS_CA_FILE`, `<PREFIX>_TLS_DOMAIN`,
/// `<PREFIX>_TLS_CLIENT_CERT_FILE` and `<PREFIX>_TLS_CLIENT_KEY_FILE`. This service has one upstream, `MEMORY`; the gateway
/// has two, and uses the identical shape for both.
pub const MEMORY: &str = "MEMORY";

/// The environment prefix of heat's second upstream, `heat-db`, its lease store
/// (stage H3). Same shape as [`MEMORY`].
pub const HEAT_DB: &str = "HEAT_DB";

/// The chart block that renders one upstream's knobs, for the refusals.
fn chart_root(prefix: &str) -> &'static str {
    match prefix {
        HEAT_DB => "heatDb",
        _ => "memory",
    }
}

/// The one client-certificate common name `memory` admits on `AdjustHeat` and
/// `ListHeatTargets` (ADR-1834). The same constant as memory's `HEAT_CALLER`.
/// `heat-db` admits the same leaf, and only it, on every verb (stage HD).
///
/// **A CONSTANT, NOT A KNOB.** Which workload may write heat is the ADR's
/// decision, not a deployment's choice.
pub const HEAT_CALLER: &str = "heat-caller";

/// What a deployment got wrong about the transport, before anything is dialled.
#[derive(Debug, thiserror::Error)]
pub enum TlsConfigError {
    #[error(
        "{0}_TLS_ENABLED must be \"1\" or \"0\" and is {1}. ADR-0845 gives this knob no \
         compiled-in default, so this service cannot guess whether to dial over TLS: leaving \
         it unset or empty is refused exactly like any other value outside the two it accepts. \
         Write \"1\" to dial over TLS or \"0\" to dial in cleartext. The chart renders this \
         from `{chart}.tls.enabled`.",
        chart = chart_root(.0)
    )]
    EnabledNotBoolean(&'static str, String),

    #[error(
        "{0}_TLS_ENABLED is set but {0}_TLS_CA_FILE names no CA bundle. TLS was asked \
         for, so this is a deployment mistake rather than a reason to connect in \
         cleartext — and it is NOT the same as leaving TLS off, which is the \
         supported way to run without one. Point {0}_TLS_CA_FILE at the PEM bundle \
         holding the authority that signed the upstream's certificate."
    )]
    NoCaFile(&'static str),

    #[error(
        "{0}_TLS_CLIENT_CERT_FILE names a client certificate but {0}_TLS_CLIENT_KEY_FILE \
         names no private key. A certificate cannot be presented without the key that \
         proves it, so this is a deployment mistake rather than a reason to dial with no \
         identity at all — dialling without one is what leaving BOTH unset means, and it \
         is the default. Point {0}_TLS_CLIENT_KEY_FILE at the private key belonging to \
         that certificate."
    )]
    ClientCertificateWithoutKey(&'static str),

    #[error(
        "{0}_TLS_CLIENT_KEY_FILE names a private key but {0}_TLS_CLIENT_CERT_FILE names no \
         certificate. A key proves a certificate and is worth nothing on its own, so this \
         is a deployment mistake rather than a reason to dial with no identity at all — \
         dialling without one is what leaving BOTH unset means, and it is the default. \
         Point {0}_TLS_CLIENT_CERT_FILE at the certificate that key belongs to."
    )]
    ClientKeyWithoutCertificate(&'static str),

    #[error(
        "{0}_TLS_ENABLED is \"1\" but {0}_TLS_CLIENT_CERT_FILE and {0}_TLS_CLIENT_KEY_FILE \
         name no client leaf. memory and heat-db each admit exactly one caller on the verbs \
         heat calls, the leaf named \"heat-caller\" (ADR-1834), so a heat that presents none \
         can do nothing. Point both at the `heat-caller` leaf the platform layer issues, or write \
         \"0\" to {0}_TLS_ENABLED to dial in cleartext."
    )]
    ClientIdentityRequired(&'static str),
}

/// Server TLS for one upstream: a CA bundle on disk, and optionally the name to
/// verify against.
///
/// **The verification domain defaults to the host being dialled**, which is what
/// [`yadgar_dial`] does with it and the reason a certificate issued for the
/// Service name works while the balancer talks to pod addresses. The override
/// exists for a certificate that names something else — a per-namespace FQDN,
/// say — and is not needed otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamTls {
    prefix: &'static str,
    ca_file: PathBuf,
    domain: Option<String>,
    client: Option<ClientIdentity>,
}

/// The certificate this service PRESENTS to the upstream, and the private key
/// that proves it — mutual TLS (ADR-0516).
///
/// **A DIFFERENT CERTIFICATE FROM THE ONE THIS SERVICE SERVES, and confusing the
/// two is not an error anybody sees at build time.** A serving leaf is issued for
/// `server auth` and a client leaf for `client auth`; a peer verifying a client
/// chain refuses a leaf that names the wrong purpose even though it trusts the
/// issuer perfectly well. That separation is what lets one authority issue both.
///
/// **The two paths live together rather than as two `Option`s**, the same shape
/// `yadgar_dial::TlsOptions` uses: one without the other is not a configuration,
/// it is a mistake, and it is caught in [`UpstreamTls::from_lookup`] rather than
/// at the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ClientIdentity {
    certificate: PathBuf,
    key: PathBuf,
}

/// What `*_TLS_ENABLED` looked like, for the refusal naming it — and the
/// reason this takes the RAW, untrimmed lookup result rather than `get`'s
/// output: an absent variable and one set to `""` or whitespace are the same
/// decision today (off would be `"0"`, and neither of these is it), but an
/// operator reading a crash loop needs to tell "I forgot this" from "I set
/// this to nothing" apart, the same distinction `env_required` makes in
/// `main.rs`.
fn describe_enabled(value: Option<&str>) -> String {
    match value.map(str::trim) {
        None => "NOT SET".to_string(),
        Some("") => "\"\" (empty)".to_string(),
        Some(other) => format!("{other:?}"),
    }
}

impl UpstreamTls {
    /// Read one upstream's transport configuration from the environment.
    ///
    /// `Ok(None)` is the explicit-cleartext answer: `{prefix}_TLS_ENABLED` is
    /// "0". There is no unconfigured answer any more (ADR-0845) — absent or
    /// anything else refuses.
    pub fn from_env(prefix: &'static str) -> Result<Option<Self>, TlsConfigError> {
        Self::from_lookup(prefix, |key| std::env::var(key).ok())
    }

    /// The same decision, over an injected lookup.
    ///
    /// **A seam, because environment variables are process-global.** A test that
    /// sets one steers every other test running in the same binary, so the
    /// decision that picks between an encrypted transport and a cleartext one
    /// could not be tested at all without this. Copied in shape from the
    /// gateway's `Attestation::from_lookup`, which exists for the same reason.
    pub fn from_lookup(
        prefix: &'static str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, TlsConfigError> {
        let get = |suffix: &str| {
            lookup(&format!("{prefix}_{suffix}"))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        // EXACTLY "1" OR "0", AND NOTHING ELSE — INCLUDING ABSENT (ADR-0845).
        // The knob used to have a compiled-in default: anything but "1" was
        // cleartext, so an unset variable and a typo both silently meant OFF.
        // ADR-0845 deletes that default.
        //
        // THE RAW LOOKUP, NOT `get`: `get` collapses absent and set-but-empty
        // into the same `None`, which is right for a PATH and wrong here —
        // `describe_enabled` names the two differently, the same
        // discrimination `env_required` makes in `main.rs`.
        let enabled_raw = lookup(&format!("{prefix}_TLS_ENABLED"));
        match enabled_raw.as_deref().map(str::trim) {
            Some("0") => {
                // THE CLIENT CERTIFICATE IS NAMED HERE TOO, and leaving it out
                // was the silent case: an operator who mounts a client leaf
                // and forgets the flag gets a cleartext hop presenting no
                // identity, and nothing says so. Mutual TLS is meaningless
                // without the encrypted transport it runs inside, so this one
                // flag turns both off.
                if get("TLS_CA_FILE").is_some() || get("TLS_CLIENT_CERT_FILE").is_some() {
                    // NOT an error. Leaving the bundle in place while the flag
                    // is off is exactly how the cut-over gets reverted, so
                    // refusing it would make the lever unusable. It is still
                    // worth a line: a deployment that believes it is
                    // encrypted and is not should be able to see that from
                    // the boot log.
                    tracing::warn!(
                        prefix,
                        "a CA bundle or a client certificate is configured but \
                         {prefix}_TLS_ENABLED is \"0\", so this upstream is dialled in \
                         CLEARTEXT and presents no identity"
                    );
                }
                return Ok(None);
            }
            Some("1") => {}
            other => {
                return Err(TlsConfigError::EnabledNotBoolean(
                    prefix,
                    describe_enabled(other),
                ))
            }
        }

        // BOTH, OR NEITHER. A certificate with no key cannot be presented and a
        // key with no certificate proves nothing, so each half alone is a
        // deployment mistake — and it is refused here rather than left to fail
        // at a handshake, where the message names neither variable.
        let client = match (get("TLS_CLIENT_CERT_FILE"), get("TLS_CLIENT_KEY_FILE")) {
            // heat ALWAYS presents its leaf (module doc, "Mutual TLS").
            (None, None) => return Err(TlsConfigError::ClientIdentityRequired(prefix)),
            (Some(certificate), Some(key)) => Some(ClientIdentity {
                certificate: PathBuf::from(certificate),
                key: PathBuf::from(key),
            }),
            (Some(_), None) => return Err(TlsConfigError::ClientCertificateWithoutKey(prefix)),
            (None, Some(_)) => return Err(TlsConfigError::ClientKeyWithoutCertificate(prefix)),
        };

        Ok(Some(Self {
            prefix,
            ca_file: PathBuf::from(get("TLS_CA_FILE").ok_or(TlsConfigError::NoCaFile(prefix))?),
            domain: get("TLS_DOMAIN"),
            client,
        }))
    }

    /// The PEM bundle holding the authorities this upstream is verified against.
    pub fn ca_file(&self) -> &Path {
        &self.ca_file
    }

    /// The name the peer's certificate is checked against, when it is not the
    /// host being dialled.
    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    /// The certificate this service presents to the upstream, when it presents
    /// one.
    ///
    /// With TLS on it is always `Some` in heat: [`UpstreamTls::from_lookup`]
    /// refuses a configuration that names no leaf (module doc, "Mutual TLS").
    pub fn client_certificate_file(&self) -> Option<&Path> {
        self.client.as_ref().map(|c| c.certificate.as_path())
    }

    /// The private key belonging to that certificate. Present exactly when
    /// [`Self::client_certificate_file`] is.
    pub fn client_key_file(&self) -> Option<&Path> {
        self.client.as_ref().map(|c| c.key.as_path())
    }

    /// The same settings as [`yadgar_dial`] takes them.
    ///
    /// **The client identity travels with them when one is configured**, so
    /// there is no second call a caller can forget to make: whatever a
    /// deployment stated about this upstream is in the value handed to
    /// `connect_tls`, identity included.
    pub fn options(&self) -> TlsOptions {
        let options = TlsOptions::new(&self.ca_file);
        let options = match &self.domain {
            None => options,
            Some(domain) => options.domain_name(domain),
        };
        match &self.client {
            None => options,
            Some(client) => options.identity(&client.certificate, &client.key),
        }
    }
}

/// Why heat's client leaf cannot be the `heat-caller` leaf.
#[derive(Debug, thiserror::Error)]
pub enum CallerError {
    #[error(
        "{prefix}_TLS_CLIENT_CERT_FILE names {path}, which cannot be read: {source}. heat \
         presents this leaf upstream, which admits only \"heat-caller\" (ADR-1834)."
    )]
    Unreadable {
        prefix: &'static str,
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "{prefix}_TLS_CLIENT_CERT_FILE names {path}, which holds no PEM certificate heat can \
         parse ({reason}). heat presents this leaf upstream, which admits only \
         \"heat-caller\" (ADR-1834)."
    )]
    Undecodable {
        prefix: &'static str,
        path: String,
        reason: String,
    },

    #[error(
        "{prefix}_TLS_CLIENT_CERT_FILE names {path}, a leaf whose common name is {found}. \
         memory and heat-db each admit exactly one caller on the verbs heat calls, \
         \"heat-caller\" (ADR-1834), so heat refuses to start rather than fail every call. \
         Mount the `heat-caller` leaf the platform layer issues."
    )]
    WrongName {
        prefix: &'static str,
        path: String,
        found: String,
    },
}

/// Refuse a client leaf whose common name is not [`HEAT_CALLER`].
///
/// The leaf is the first certificate in `<PREFIX>_TLS_CLIENT_CERT_FILE`. The
/// subject must carry exactly one common name, and it must be `heat-caller`:
/// memory reads the name with the same `leaf_common_name` and admits no other
/// (ADR-1834).
/// [`UpstreamTls::from_lookup`] already refused a configuration with no leaf,
/// so a `None` here cannot occur; it is accepted as nothing to check.
pub fn check_caller(tls: &UpstreamTls) -> Result<(), CallerError> {
    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::CertificateDer;

    let Some(path) = tls.client_certificate_file() else {
        return Ok(());
    };
    let shown = path.display().to_string();
    let prefix = tls.prefix;
    // ADR-0523-WATCHED: UpstreamTls
    let bytes = std::fs::read(path).map_err(|source| CallerError::Unreadable {
        prefix,
        path: shown.clone(),
        source,
    })?;
    let leaf = CertificateDer::from_pem_slice(&bytes).map_err(|e| CallerError::Undecodable {
        prefix,
        path: shown.clone(),
        reason: e.to_string(),
    })?;
    // memory's gate reads the name with this same function (ADR-1834), so the
    // two sides cannot parse it two ways.
    match yadgar_lifecycle::serve_tls::leaf_common_name(&leaf) {
        Some(name) if name == HEAT_CALLER => Ok(()),
        Some(name) => Err(CallerError::WrongName {
            prefix,
            path: shown,
            found: format!("{name:?}"),
        }),
        None => Err(CallerError::WrongName {
            prefix,
            path: shown,
            found: "absent, ambiguous or not a parsable certificate".to_string(),
        }),
    }
}

/// Connect to `memory` and return a load-balanced [`Channel`].
///
/// `memory`'s Service is headless (D23), so this goes through `yadgar_dial` —
/// one long-lived HTTP/2 connection per pod, re-resolved every 5s — rather than
/// a plain single-endpoint `Endpoint::connect`.
///
/// **`tls` decides the transport, and there is no third state.** `None` is the
/// cleartext path this service has always taken; `Some` is the same balancing
/// with the connection encrypted and the peer verified, and it returns an error
/// rather than a cleartext channel if the bundle is unusable.
pub async fn connect(
    host: &str,
    port: u16,
    tls: Option<&UpstreamTls>,
    timeout: Duration,
) -> Result<Channel, BalanceError> {
    match tls {
        None => yadgar_dial::connect_with_request_timeout(host, port, timeout).await,
        Some(tls) => {
            yadgar_dial::connect_tls_with_request_timeout(host, port, &tls.options(), timeout).await
        }
    }
}

/// The environment variable that bounds how long one request to `memory` may wait
/// for a peer that is connected and never replies (ADR-0925 Q-C1).
pub const REQUEST_TIMEOUT: &str = "MEMORY_REQUEST_TIMEOUT_SECONDS";

/// The chart key that renders [`REQUEST_TIMEOUT`]. Named, not derived, for the
/// reason [`CHART_KEY`] is.
pub const REQUEST_TIMEOUT_CHART_KEY: &str = "memory.requestTimeoutSeconds";

/// The request timeout for the `memory` hop, read through `lookup`.
///
/// **NO COMPILED-IN DEFAULT (ADR-0569, ADR-0925 Q-C1).** `yadgar_dial` refuses
/// an unset or empty value, a non-integer, and anything outside
/// [`yadgar_dial::min_request_timeout`]..=[`yadgar_dial::max_request_timeout`],
/// each refusal naming [`REQUEST_TIMEOUT`] and [`REQUEST_TIMEOUT_CHART_KEY`].
/// The chart's default of 14 lives in `chart/values.yaml` (H4), not here.
pub fn request_timeout_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Duration, RequestTimeoutError> {
    yadgar_dial::request_timeout_from_lookup(lookup, REQUEST_TIMEOUT, REQUEST_TIMEOUT_CHART_KEY)
}

/// [`request_timeout_from_lookup`] over the process environment.
pub fn request_timeout_from_env() -> Result<Duration, RequestTimeoutError> {
    request_timeout_from_lookup(|key| std::env::var(key).ok())
}

#[cfg(test)]
mod tests;

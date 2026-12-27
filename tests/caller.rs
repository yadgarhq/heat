//! Stage H1 of `plans/the-background-modules.md` (yadgarhq/docs), criterion 3:
//! given a stub `memory` server that records the peer certificate, when heat
//! opens its channel, then the client certificate's common name is
//! `heat-caller`.
//!
//! **THE STUB IS A BARE TLS ACCEPTOR, NOT A `MemoryService` SERVER.** heat
//! generates no server for memory's API (H0), and a test does not add one. The
//! stub requires a client certificate, records it at the handshake, and closes.
//! The call heat sends through the channel then fails; the handshake before it
//! is what this criterion is about.
//!
//! **THE DIAL IS LAZY (ADR-0532)**, so the binary opens no connection in H1.
//! The test drives the library's `upstream::connect` with the configuration
//! `main` reads, through the same `from_lookup` over the `MEMORY_TLS_*` names,
//! and sends one call to make the channel connect.
//!
//! **THE NAME IS heat's OWN CHECK, NOT ONLY THE FIXTURE'S.** A test that mints a
//! `heat-caller` leaf and reads `heat-caller` back proves only its fixture. So
//! heat checks the common name of its client leaf at boot and refuses any other
//! (memory admits that one name and no other, ADR-1834), and with TLS on it
//! refuses to dial with no client leaf at all. Both refusals are tested here,
//! through the library and through the real binary.

mod support;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use rustls_pki_types::pem::PemObject;
use support::{cleartext_env, describe, run_to_exit};
use tokio_rustls::rustls;
use yadgar_heat::api::memory_service_client::MemoryServiceClient;
use yadgar_heat::messages::yadgar::memoryapi::v1::ListHeatTargetsRequest;
use yadgar_heat::upstream::{self, UpstreamTls, HEAT_CALLER, MEMORY};

const SERVED_NAME: &str = "localhost";

/// A test authority and a server leaf for `localhost`, minted per run.
struct Pki {
    ca: CertifiedIssuer<'static, KeyPair>,
    server_cert: String,
    server_key: String,
}

/// A client leaf on disk, PEM, with common name `cn`.
struct Leaf {
    cert: TempPem,
    key: TempPem,
}

fn pki() -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "yadgar-heat caller test authority");
    let ca = CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();

    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![SERVED_NAME.to_string()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params
        .distinguished_name
        .push(DnType::CommonName, SERVED_NAME);
    let cert = params.signed_by(&key, &ca).unwrap();
    Pki {
        server_cert: cert.pem(),
        server_key: key.serialize_pem(),
        ca,
    }
}

impl Pki {
    fn leaf(&self, cn: &str) -> Leaf {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.distinguished_name.push(DnType::CommonName, cn);
        let cert = params.signed_by(&key, &self.ca).unwrap();
        Leaf {
            cert: TempPem::with(&cert.pem()),
            key: TempPem::with(&key.serialize_pem()),
        }
    }

    fn ca_file(&self) -> TempPem {
        TempPem::with(&self.ca.pem())
    }
}

/// A PEM on disk that deletes itself: heat reads paths (D80).
struct TempPem(PathBuf);

impl TempPem {
    fn with(contents: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "yadgar-heat-caller-{}-{}.pem",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn arg(&self) -> String {
        self.0.display().to_string()
    }
}

impl Drop for TempPem {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `UpstreamTls` the way `main` reads it: `from_lookup` over the `MEMORY_TLS_*`
/// names, never assembled by hand.
fn upstream_tls(vars: &[(&str, String)]) -> Result<Option<UpstreamTls>, String> {
    UpstreamTls::from_lookup(MEMORY, |key| {
        vars.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    })
    .map_err(|e| e.to_string())
}

fn tls_vars(ca: &TempPem, leaf: Option<&Leaf>) -> Vec<(&'static str, String)> {
    let mut vars = vec![
        ("MEMORY_TLS_ENABLED", "1".to_string()),
        ("MEMORY_TLS_CA_FILE", ca.arg()),
        ("MEMORY_TLS_DOMAIN", SERVED_NAME.to_string()),
    ];
    if let Some(leaf) = leaf {
        vars.push(("MEMORY_TLS_CLIENT_CERT_FILE", leaf.cert.arg()));
        vars.push(("MEMORY_TLS_CLIENT_KEY_FILE", leaf.key.arg()));
    }
    vars
}

/// The stub `memory`: on 127.0.0.1, it requires a client certificate issued by
/// the test authority, sends the common name of the first one it sees, and
/// closes the connection.
async fn stub_memory(p: &Pki) -> (u16, tokio::sync::mpsc::Receiver<String>) {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(p.ca.der().clone()).unwrap();
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .unwrap();
    let chain =
        vec![rustls_pki_types::CertificateDer::from_pem_slice(p.server_cert.as_bytes()).unwrap()];
    let key = rustls_pki_types::PrivateKeyDer::from_pem_slice(p.server_key.as_bytes()).unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(tls) = acceptor.accept(stream).await else {
                continue;
            };
            let (_, session) = tls.get_ref();
            if let Some(leaf) = session.peer_certificates().and_then(|c| c.first()) {
                let _ = tx.send(common_name(leaf.as_ref())).await;
            }
        }
    });
    (port, rx)
}

/// The one common name in a DER certificate's subject, read as memory reads it.
fn common_name(der: &[u8]) -> String {
    yadgar_lifecycle::serve_tls::leaf_common_name(&rustls_pki_types::CertificateDer::from(
        der.to_vec(),
    ))
    .expect("the leaf names exactly one common name")
}

#[test]
fn the_caller_constant_is_memorys() {
    assert_eq!(HEAT_CALLER, "heat-caller");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_client_certificate_heat_presents_names_heat_caller() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf(HEAT_CALLER);
    let tls = upstream_tls(&tls_vars(&ca, Some(&leaf)))
        .expect("a complete configuration")
        .expect("TLS is on");
    upstream::check_caller(&tls).expect("the leaf names heat-caller");

    let (port, mut seen) = stub_memory(&p).await;
    let channel = upstream::connect("127.0.0.1", port, Some(&tls), Duration::from_secs(14))
        .await
        .expect("the channel is built");
    // The stub closes after the handshake, so the call fails. It makes the
    // lazy channel connect.
    let _ = MemoryServiceClient::new(channel)
        .list_heat_targets(ListHeatTargetsRequest::default())
        .await;

    let cn = tokio::time::timeout(Duration::from_secs(20), seen.recv())
        .await
        .expect("the stub saw a handshake within 20 s")
        .expect("the stub recorded a client certificate");
    assert_eq!(cn, HEAT_CALLER);
}

#[test]
fn a_leaf_with_another_name_is_refused() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf("gateway-caller");
    let tls = upstream_tls(&tls_vars(&ca, Some(&leaf)))
        .expect("a complete configuration")
        .expect("TLS is on");
    let err = upstream::check_caller(&tls)
        .expect_err("only heat-caller is heat's name")
        .to_string();
    for needle in [
        "MEMORY_TLS_CLIENT_CERT_FILE",
        "heat-caller",
        "gateway-caller",
    ] {
        assert!(
            err.contains(needle),
            "the refusal must name {needle}; got: {err}"
        );
    }
}

#[test]
fn a_certificate_that_cannot_be_read_is_refused_naming_its_knob() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf(HEAT_CALLER);
    let mut vars = tls_vars(&ca, Some(&leaf));
    for (k, v) in &mut vars {
        if *k == "MEMORY_TLS_CLIENT_CERT_FILE" {
            *v = ca.path().with_extension("absent").display().to_string();
        }
    }
    let tls = upstream_tls(&vars).unwrap().unwrap();
    let err = upstream::check_caller(&tls)
        .expect_err("no file")
        .to_string();
    assert!(
        err.contains("MEMORY_TLS_CLIENT_CERT_FILE"),
        "the refusal must name the knob; got: {err}"
    );
}

#[test]
fn tls_on_with_no_client_leaf_is_refused() {
    let p = pki();
    let ca = p.ca_file();
    let err = upstream_tls(&tls_vars(&ca, None))
        .expect_err("memory admits heat-caller only, so heat must present it");
    assert!(
        err.contains("MEMORY_TLS_CLIENT_CERT_FILE") && err.contains("heat-caller"),
        "the refusal must name the knob and the caller; got: {err}"
    );
}

/// The real binary refuses its boot on a leaf with another name, before it
/// listens.
#[test]
fn the_binary_refuses_a_leaf_with_another_name() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf("gateway-caller");
    let tls = tls_vars(&ca, Some(&leaf));
    let mut vars: Vec<(&str, &str)> = cleartext_env()
        .into_iter()
        .filter(|(k, _)| *k != "MEMORY_TLS_ENABLED")
        .collect();
    vars.extend(tls.iter().map(|(k, v)| (*k, v.as_str())));

    let (status, output) = run_to_exit(&vars);
    assert_eq!(
        status.code(),
        Some(1),
        "the boot must refuse ({}); output:\n{output}",
        describe(Some(status))
    );
    assert!(
        output.contains("Error: ") && output.contains("heat-caller"),
        "the refusal must name heat-caller; output:\n{output}"
    );
    assert!(
        !output.contains("\"heat listening\""),
        "the refusal must come before the listener opens; output:\n{output}"
    );
}

/// ADR-0523: the client leaf and its key join the watch set, so a rotated
/// leaf restarts the pod instead of expiring under it. This is the member
/// whose loss fails hardest (`src/rotate.rs`).
#[test]
fn the_client_leaf_and_its_key_are_watched() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf(HEAT_CALLER);
    let tls = upstream_tls(&tls_vars(&ca, Some(&leaf))).unwrap().unwrap();
    let config = yadgar_heat::rotate::Configuration::under(ca.path().with_extension("d"));
    std::fs::create_dir_all(config.path().parent().unwrap()).unwrap();
    std::fs::write(config.path(), support::FIXTURE).unwrap();
    let shared = TempFile(config.path().to_path_buf());

    let inputs = yadgar_heat::rotate::watch_set(None, Some(&tls), None, &config);
    let watched: Vec<PathBuf> = inputs.watched().iter().map(|p| p.to_path_buf()).collect();
    for want in [
        ca.path(),
        leaf.cert.path(),
        leaf.key.path(),
        shared.0.as_path(),
    ] {
        assert!(
            watched.iter().any(|w| w == want),
            "{} must be watched; the set is {watched:?}",
            want.display()
        );
    }
}

/// ADR-0523, stage H3: heat-db's CA bundle and the leaf heat presents to it
/// join the watch set too, as the fourth member.
#[test]
fn the_heat_db_ca_and_leaf_are_watched() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf(HEAT_CALLER);
    let vars = [
        ("HEAT_DB_TLS_ENABLED", "1".to_string()),
        ("HEAT_DB_TLS_CA_FILE", ca.arg()),
        ("HEAT_DB_TLS_CLIENT_CERT_FILE", leaf.cert.arg()),
        ("HEAT_DB_TLS_CLIENT_KEY_FILE", leaf.key.arg()),
    ];
    let tls = UpstreamTls::from_lookup(upstream::HEAT_DB, |key| {
        vars.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    })
    .unwrap()
    .unwrap();
    upstream::check_caller(&tls).expect("the leaf names heat-caller");
    let config = yadgar_heat::rotate::Configuration::under(ca.path().with_extension("d"));
    std::fs::create_dir_all(config.path().parent().unwrap()).unwrap();
    std::fs::write(config.path(), support::FIXTURE).unwrap();
    let _shared = TempFile(config.path().to_path_buf());

    let inputs = yadgar_heat::rotate::watch_set(None, None, Some(&tls), &config);
    let watched: Vec<PathBuf> = inputs.watched().iter().map(|p| p.to_path_buf()).collect();
    for want in [ca.path(), leaf.cert.path(), leaf.key.path()] {
        assert!(
            watched.iter().any(|w| w == want),
            "{} must be watched; the set is {watched:?}",
            want.display()
        );
    }
}

/// A heat-db leaf with another name refuses, naming the heat-db knob.
#[test]
fn a_heat_db_leaf_with_another_name_refuses_naming_the_heat_db_knob() {
    let p = pki();
    let ca = p.ca_file();
    let leaf = p.leaf("not-heat");
    let vars = [
        ("HEAT_DB_TLS_ENABLED", "1".to_string()),
        ("HEAT_DB_TLS_CA_FILE", ca.arg()),
        ("HEAT_DB_TLS_CLIENT_CERT_FILE", leaf.cert.arg()),
        ("HEAT_DB_TLS_CLIENT_KEY_FILE", leaf.key.arg()),
    ];
    let tls = UpstreamTls::from_lookup(upstream::HEAT_DB, |key| {
        vars.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    })
    .unwrap()
    .unwrap();
    let message = upstream::check_caller(&tls).unwrap_err().to_string();
    assert!(
        message.contains("HEAT_DB_TLS_CLIENT_CERT_FILE"),
        "got: {message}"
    );
}

/// A file that deletes itself and its directory.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent().and_then(Path::parent) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

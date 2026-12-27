//! `S`, a throwaway `heat-db`, and the heat processes that use it (stage H3,
//! `tests/lease_store.rs`).
//!
//! **THE REAL heat-db, v0.1.1.** The binary is copied out of the published
//! image, pinned by digest ([`HEAT_DB_IMAGE`]), with `docker create` and
//! `docker cp`. No container runs: the static binary runs here, under the same
//! mount namespace as heat (`support::Booted`), because it reads the same
//! fixed `shared.yaml` path. It stores its one row in the MariaDB that
//! `YADGAR_TEST_DSN` names, the engine the CI test job provides.
//!
//! **MUTUAL TLS, AS DEPLOYED.** heat-db admits the `heat-caller` client leaf
//! only, and answers `PERMISSION_DENIED` to any other caller (stage HD). So
//! heat-db serves with `LISTEN_TLS_CLIENT_AUTH` `required`, and each heat
//! process presents a `heat-caller` leaf. The authority and both leaves are
//! minted per run, never checked in.
//!
//! **NO SKIP.** An unset `YADGAR_TEST_DSN`, a missing `docker` or a refused
//! mount namespace fails the test with the reason (`no-test-skips`).
//!
//! **HOLDING IS READ FROM `/metrics`**, the gauge `yadgar_heat_lease_held` of
//! each process: heat's lock file holds no SQL client (`tests/boot.rs`).

#![allow(dead_code)]

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};

use crate::support::{cleartext_env, Booted, BOOT_DEADLINE};

/// heat-db v0.1.1, by digest (D61). heatdb/v1 at proto v10.2.0, which proto
/// v10.3.0 (heat's pin) carries unchanged.
pub const HEAT_DB_IMAGE: &str =
    "ghcr.io/yadgarhq/heat-db@sha256:7faffa4813ca7d2bb11cb1906d8de65926c2d93aef15fbc5268615c2da32019a";

/// The lease TTL every process here runs with: the knob's minimum, so the
/// criteria take seconds, not minutes.
pub const LEASE_SECONDS: u64 = 30;

/// The name heat-db's serving leaf carries, and heat verifies.
const SERVED_NAME: &str = "localhost";

/// The heat-db binary, copied out of [`HEAT_DB_IMAGE`] once per test target.
pub fn heat_db_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let digest = HEAT_DB_IMAGE.rsplit(':').next().expect("a digest");
        let dir =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("heat-db-{}", &digest[..16]));
        let bin = dir.join("yadgar-heat-db");
        if bin.exists() {
            return bin;
        }
        std::fs::create_dir_all(&dir).expect("the binary's directory must be created");
        let created = docker(&["create", HEAT_DB_IMAGE]);
        let id = created.trim().to_string();
        let staged = dir.join("yadgar-heat-db.partial");
        let copied = Command::new("docker")
            .args(["cp", &format!("{id}:/yadgar-heat-db")])
            .arg(&staged)
            .status();
        let _ = Command::new("docker").args(["rm", &id]).output();
        let copied = copied.unwrap_or_else(|e| panic!("`docker cp` could not be started: {e}"));
        assert!(copied.success(), "`docker cp` failed: {copied}");
        std::fs::rename(&staged, &bin).expect("the binary must be moved into place");
        bin
    })
}

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("`docker` could not be started: {e}"));
    assert!(
        out.status.success(),
        "`docker {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A port nothing listens on now. The listener is dropped before the port is
/// handed out; the window is short and loopback only.
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a loopback port")
}

/// The engine `YADGAR_TEST_DSN` names: `mysql://user:password@host:port/db`.
struct Engine {
    user: String,
    password: String,
    host: String,
    port: String,
    database: String,
}

fn engine() -> Engine {
    let dsn = std::env::var("YADGAR_TEST_DSN").expect(
        "YADGAR_TEST_DSN is unset; heat-db needs a real MariaDB (the CI test job provides one)",
    );
    let rest = dsn.strip_prefix("mysql://").expect("a mysql:// DSN");
    let (auth, rest) = rest.split_once('@').expect("user:password@ in the DSN");
    let (user, password) = auth.split_once(':').expect("user:password in the DSN");
    let (addr, database) = rest.split_once('/').expect("/database in the DSN");
    let (host, port) = addr.split_once(':').expect("host:port in the DSN");
    Engine {
        user: user.into(),
        password: password.into(),
        host: host.into(),
        port: port.into(),
        database: database.into(),
    }
}

/// A per-test directory of PEM files and the database password file.
pub struct Files(PathBuf);

impl Files {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "yadgar-heat-lease-store-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("the files directory must be created");
        Self(dir)
    }

    fn write(&self, name: &str, contents: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, contents).expect("a test file must be written");
        path.display().to_string()
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The authority, heat-db's serving leaf and heat's `heat-caller` leaf.
pub struct Pki {
    files: Files,
    pub ca: String,
    server_cert: String,
    server_key: String,
    client_cert: String,
    client_key: String,
    password: String,
}

impl Pki {
    /// Mint all three, per run.
    pub fn mint() -> Self {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "yadgar-heat lease-store test authority");
        let ca = CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();

        let server_key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![SERVED_NAME.to_string()]).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params
            .distinguished_name
            .push(DnType::CommonName, SERVED_NAME);
        let server = params.signed_by(&server_key, &ca).unwrap();

        let client_key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params
            .distinguished_name
            .push(DnType::CommonName, "heat-caller");
        let client = params.signed_by(&client_key, &ca).unwrap();

        let files = Files::new();
        let password = engine().password;
        Self {
            ca: files.write("ca.pem", &ca.pem()),
            server_cert: files.write("server.crt", &server.pem()),
            server_key: files.write("server.key", &server_key.serialize_pem()),
            client_cert: files.write("client.crt", &client.pem()),
            client_key: files.write("client.key", &client_key.serialize_pem()),
            password: files.write("password", &password),
            files,
        }
    }
}

/// `S`: a running heat-db.
pub struct HeatDb {
    booted: Booted,
    pub port: u16,
}

impl HeatDb {
    /// Start heat-db against the engine, serving mutual TLS on loopback.
    pub fn start(pki: &Pki) -> Self {
        let e = engine();
        let port = free_port();
        let listen = format!("127.0.0.1:{port}");
        let metrics = format!("127.0.0.1:{}", free_port());
        let vars: Vec<(&str, &str)> = vec![
            ("LISTEN", &listen),
            ("METRICS_LISTEN", &metrics),
            ("DB_PASSWORD_FILE", &pki.password),
            ("DB_HOST", &e.host),
            ("DB_PORT", &e.port),
            ("DB_NAME", &e.database),
            ("DB_USER", &e.user),
            ("DB_SSL_MODE", "disabled"),
            // heat-db's chart defaults (`chart/values.yaml`, v0.1.1).
            ("DB_MAX_CONNECTIONS", "3"),
            ("DB_ENGINE_MAX_CONNECTIONS", "151"),
            ("DB_ENGINE_OPERATOR_RESERVE", "5"),
            ("DB_ACQUIRE_TIMEOUT_SECONDS", "12"),
            ("DB_IDLE_TIMEOUT_SECONDS", "600"),
            ("DB_MAX_LIFETIME_SECONDS", "1800"),
            ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
            ("REPLICAS", "1"),
            ("LISTEN_TLS_ENABLED", "1"),
            ("LISTEN_TLS_CERT_FILE", &pki.server_cert),
            ("LISTEN_TLS_KEY_FILE", &pki.server_key),
            ("LISTEN_TLS_CLIENT_AUTH", "required"),
            ("LISTEN_TLS_CLIENT_CA_FILE", &pki.ca),
            ("LISTEN_MAX_CONCURRENT_STREAMS", "256"),
            ("LISTEN_KEEPALIVE_INTERVAL_SECS", "30"),
            ("LISTEN_KEEPALIVE_TIMEOUT_SECS", "10"),
            ("LISTEN_MAX_HEADER_LIST_BYTES", "16384"),
            ("LISTEN_MAX_CONNECTION_AGE_SECS", "1800"),
        ];
        let mut booted = Booted::start_bin(heat_db_binary(), &vars);
        booted.wait_for_line("the \"heat-db listening\" line", BOOT_DEADLINE, |l| {
            l.contains("\"heat-db listening\"")
        });
        Self { booted, port }
    }
}

/// One heat process.
pub struct Heat {
    pub booted: Booted,
    metrics: SocketAddr,
}

impl Heat {
    /// Start heat against heat-db on `heat_db_port` as `holder`, dialling a
    /// stub `memory` at `memory`. The pass is due from 00:00 UTC, so a holder
    /// that held the lease would call `memory` at once.
    pub fn start(pki: &Pki, heat_db_port: u16, holder: &str, memory: SocketAddr) -> Self {
        let metrics: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
        let metrics_text = metrics.to_string();
        let memory_port = memory.port().to_string();
        let heat_db_port = heat_db_port.to_string();
        let lease = LEASE_SECONDS.to_string();
        let mut vars: Vec<(&str, &str)> = cleartext_env()
            .into_iter()
            .filter(|(k, _)| {
                !matches!(
                    *k,
                    "METRICS_LISTEN" | "MEMORY_PORT" | "LEASE_SECONDS" | "SCHEDULE_HOUR_UTC"
                ) && !k.starts_with("HEAT_DB_")
            })
            .collect();
        vars.extend([
            ("METRICS_LISTEN", metrics_text.as_str()),
            ("MEMORY_PORT", memory_port.as_str()),
            ("LEASE_SECONDS", lease.as_str()),
            ("SCHEDULE_HOUR_UTC", "0"),
            ("HEAT_DB_ENABLED", "1"),
            ("HEAT_DB_HOST", "127.0.0.1"),
            ("HEAT_DB_PORT", heat_db_port.as_str()),
            ("HEAT_DB_HOLDER", holder),
            ("HEAT_DB_REQUEST_TIMEOUT_SECONDS", "14"),
            ("HEAT_DB_TLS_ENABLED", "1"),
            ("HEAT_DB_TLS_CA_FILE", pki.ca.as_str()),
            ("HEAT_DB_TLS_DOMAIN", SERVED_NAME),
            ("HEAT_DB_TLS_CLIENT_CERT_FILE", pki.client_cert.as_str()),
            ("HEAT_DB_TLS_CLIENT_KEY_FILE", pki.client_key.as_str()),
        ]);
        let mut booted = Booted::start(&vars);
        booted.wait_until_listening();
        Self { booted, metrics }
    }

    /// `yadgar_heat_lease_held` as `/metrics` reports it, or `None` before
    /// the first tick sets it.
    pub fn held(&self) -> Option<f64> {
        let mut stream = TcpStream::connect_timeout(&self.metrics, Duration::from_secs(2)).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        stream
            .write_all(b"GET /metrics HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .ok()?;
        let mut body = String::new();
        stream.read_to_string(&mut body).ok()?;
        body.lines()
            .find_map(|l| l.strip_prefix("yadgar_heat_lease_held "))
            .and_then(|v| v.trim().parse().ok())
    }

    /// Whether this process reports the lease held.
    pub fn holds(&self) -> bool {
        self.held() == Some(1.0)
    }
}

/// Poll `check` every 100 ms until it holds, and return how long it took, or
/// `None` on `deadline`.
pub fn within(deadline: Duration, mut check: impl FnMut() -> bool) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() <= deadline {
        if check() {
            return Some(start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

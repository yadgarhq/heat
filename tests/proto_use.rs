//! Stage H0 of `plans/the-background-modules.md` (yadgarhq/docs): heat's proto
//! use. heat is a client of `yadgar.memoryapi.v1.MemoryService`, and it never
//! reaches memory's store tier (ADR-0610, ADR-0613). Stage H3 adds the one
//! other service heat calls, its own lease store
//! `yadgar.heatdb.v1.HeatDbService` (OR2 (a)).

use std::fs;
use std::path::{Path, PathBuf};

use yadgar_heat::api::memory_service_client::MemoryServiceClient;
use yadgar_heat::messages::yadgar::memoryapi::v1::{AdjustHeatRequest, ListHeatTargetsRequest};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The non-comment, non-blank lines of a repository file.
fn entries(name: &str) -> Vec<String> {
    let text = fs::read_to_string(root().join(name)).expect("file is readable");
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// Every regular file under `dir`, recursively.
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

/// The text of every generated Rust file in this build's OUT_DIR.
fn generated() -> Vec<(PathBuf, String)> {
    files(Path::new(env!("OUT_DIR")))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .map(|p| {
            let text = fs::read_to_string(&p).expect("generated file is readable");
            (p, text)
        })
        .collect()
}

#[test]
fn proto_paths_lists_exactly_memoryapi_common_and_heatdb() {
    let mut got = entries("PROTO_PATHS");
    got.sort();
    assert_eq!(
        got,
        vec![
            "yadgar/common/v1",
            "yadgar/heatdb/v1",
            "yadgar/memoryapi/v1"
        ]
    );
}

#[test]
fn proto_version_carries_adjust_heat_and_list_heat_targets() {
    let version = entries("PROTO_VERSION");
    assert_eq!(version.len(), 1, "PROTO_VERSION names one tag");
    assert!(version[0].starts_with('v'), "a proto tag, not a branch");
    let proto = fs::read_to_string(root().join("proto/yadgar/memoryapi/v1/memoryapi.proto"))
        .expect("memoryapi.proto is vendored");
    for rpc in [
        "rpc AdjustHeat(AdjustHeatRequest)",
        "rpc ListHeatTargets(ListHeatTargetsRequest)",
    ] {
        assert!(proto.contains(rpc), "vendored memoryapi.proto lacks {rpc}");
    }
}

#[test]
fn src_never_names_the_store_tier() {
    for path in files(&root().join("src")) {
        let text = fs::read_to_string(&path).expect("source is readable");
        for name in ["yadgar.memory.v1", "MemoryDbService", "memory_db_service"] {
            assert!(!text.contains(name), "{} names {name}", path.display());
        }
    }
}

#[test]
fn build_generates_the_memory_service_client_and_no_server() {
    let all = generated();
    assert!(
        all.iter()
            .any(|(_, t)| t.contains("pub struct MemoryServiceClient")),
        "no MemoryServiceClient was generated"
    );
    assert!(
        all.iter()
            .any(|(_, t)| t.contains("pub struct HeatDbServiceClient")),
        "no HeatDbServiceClient was generated (H3)"
    );
    for (path, text) in &all {
        for name in [
            "memory_service_server",
            "heat_db_service_server",
            "_server {",
            "MemoryDbServiceClient",
        ] {
            assert!(!text.contains(name), "{} contains {name}", path.display());
        }
    }
}

/// Compiles only if the generated client has both verbs heat calls, with the
/// request types memory M13 and M25 define.
#[test]
fn the_client_has_adjust_heat_and_list_heat_targets() {
    async fn _calls(mut client: MemoryServiceClient<tonic::transport::Channel>) {
        let _ = client.adjust_heat(AdjustHeatRequest::default()).await;
        let _ = client
            .list_heat_targets(ListHeatTargetsRequest::default())
            .await;
    }
}

/// Compiles only if the generated heat-db client has the three lease verbs
/// (stage HD, `heatdb/v1`).
#[test]
fn the_heat_db_client_has_the_three_lease_verbs() {
    use yadgar_heat::heatdb_api::heat_db_service_client::HeatDbServiceClient;
    use yadgar_heat::messages::yadgar::heatdb::v1::{
        AcquireLeaseRequest, ReleaseLeaseRequest, RenewLeaseRequest,
    };
    async fn _calls(mut client: HeatDbServiceClient<tonic::transport::Channel>) {
        let _ = client.acquire_lease(AcquireLeaseRequest::default()).await;
        let _ = client.renew_lease(RenewLeaseRequest::default()).await;
        let _ = client.release_lease(ReleaseLeaseRequest::default()).await;
    }
}

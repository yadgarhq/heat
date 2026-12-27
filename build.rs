// Types are GENERATED from the vendored contract, never hand-written (D16). The
// protos come from proto/, vendored at the tag in PROTO_VERSION (D70), so this
// build reaches no network and needs no credentials.
//
// TWO PASSES, so that the one service heat calls is the only service with
// generated code (stage H0, plans/the-background-modules.md in yadgarhq/docs).
//
// `memoryapi.proto` imports `memory.proto`, and that file also declares
// memory's store service. prost-build generates code for every file in the
// descriptor set it gets, imports included, so one pass would mint a client
// for that store service, which heat must never dial: only `memory` calls
// `memory-db` (ADR-0610, ADR-0613). So:
//
//   1. all four vendored files are compiled for their MESSAGES only (no client,
//      no server), and protoc's descriptor set is kept;
//   2. a descriptor set that holds `memoryapi.proto` alone is compiled for a
//      CLIENT only. Every message it names points at the pass-1 module tree
//      through `extern_path`, so pass 2 emits the client and nothing else.
//
// The package names below appear only to say where the pass-1 messages live.
use std::path::PathBuf;

use prost::Message;

use std::path::Path;

/// Where `google/protobuf/*.proto` lives.
///
/// `buf export` deliberately does not emit the well-known types — protoc is
/// expected to supply them — but a SYSTEM protoc only finds them if its include
/// directory is on the path. Honour `PROTOC_INCLUDE` when set, otherwise add
/// `/usr/include` if it actually contains them, otherwise add nothing and let
/// protoc use its own.
fn well_known_include() -> Option<String> {
    if let Ok(dir) = std::env::var("PROTOC_INCLUDE") {
        return Some(dir);
    }
    Path::new("/usr/include/google/protobuf/timestamp.proto")
        .exists()
        .then(|| "/usr/include".to_string())
}

/// The vendored files, in dependency order.
const PROTOS: [&str; 4] = [
    "proto/yadgar/common/v1/common.proto",
    "proto/yadgar/tag/v1/tag.proto",
    "proto/yadgar/memory/v1/memory.proto",
    "proto/yadgar/memoryapi/v1/memoryapi.proto",
];

/// The one file pass 2 compiles, as protoc names it in the descriptor set.
const CLIENT_FILE: &str = "yadgar/memoryapi/v1/memoryapi.proto";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto");
    println!("cargo:rerun-if-env-changed=PROTOC_INCLUDE");

    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    let fds_path = out.join("vendored.fds");

    let mut includes = vec!["proto".to_string()];
    includes.extend(well_known_include());
    let includes: Vec<&str> = includes.iter().map(String::as_str).collect();

    // Pass 1: messages only. `include_file` writes the module tree that
    // src/lib.rs includes as `messages`.
    tonic_prost_build::configure()
        .build_client(false)
        .build_server(false)
        .file_descriptor_set_path(&fds_path)
        .include_file("messages.rs")
        .compile_protos(&PROTOS, &includes[..])?;

    // Pass 2: the client of `MemoryService`, no server, no message. It writes
    // into its own directory, so the file names of the two passes never meet.
    let mut fds = prost_types::FileDescriptorSet::decode(std::fs::read(&fds_path)?.as_slice())?;
    fds.file.retain(|f| f.name() == CLIENT_FILE);
    if fds.file.len() != 1 {
        return Err(format!("{CLIENT_FILE} is not in the descriptor set").into());
    }
    let client_dir = out.join("client");
    std::fs::create_dir_all(&client_dir)?;
    tonic_prost_build::configure()
        .build_client(true)
        .build_server(false)
        .out_dir(&client_dir)
        .extern_path(".yadgar.common.v1", "crate::messages::yadgar::common::v1")
        .extern_path(".yadgar.tag.v1", "crate::messages::yadgar::tag::v1")
        .extern_path(".yadgar.memory.v1", "crate::messages::yadgar::memory::v1")
        .extern_path(
            ".yadgar.memoryapi.v1",
            "crate::messages::yadgar::memoryapi::v1",
        )
        .compile_fds(fds)?;
    Ok(())
}

//! `heat`: the nightly memory heat decay (ADR-1720, ADR-1722).
//!
//! Stage H0 of `plans/the-background-modules.md` (yadgarhq/docs): the
//! generated client of memory's logic tier. build.rs writes both trees.

/// The messages of `memoryapi.proto` and of its import closure, generated
/// without any client or server (build.rs, pass 1).
#[allow(clippy::all)]
pub mod messages {
    include!(concat!(env!("OUT_DIR"), "/messages.rs"));
}

/// The client of `yadgar.memoryapi.v1.MemoryService`, the one service heat
/// calls (build.rs, pass 2). No server is generated, and no other client.
#[allow(clippy::all)]
pub mod api {
    include!(concat!(env!("OUT_DIR"), "/client/yadgar.memoryapi.v1.rs"));
}

//! `heat`: the nightly memory heat decay (ADR-1720, ADR-1722).
//!
//! Stage H1 of `plans/the-background-modules.md` (yadgarhq/docs): the
//! skeleton. heat boots, reads its knobs with no compiled-in default
//! (ADR-0569), serves gRPC health and reflection only, and dials `memory`
//! presenting the `heat-caller` client leaf (ADR-1834). The pass is H2.
//!
//! **It holds no store (ADR-0610, ADR-0613).** There is no sqlx and no
//! `yadgar-store` in this crate's dependency tree: heat reaches memories only
//! through `memory`'s logic tier. Its lease store is `heat-db`, reached
//! through a client in H3.
//!
//! Stage H2 adds the job: [`job`] runs the leased nightly `AdjustHeat` pass,
//! [`lease`] is the `Lease` trait it is written against, [`schedule`] decides
//! when a pass is due, and [`metrics`] holds its counters and gauges.

#![forbid(unsafe_code)]

pub mod health;
pub mod job;
pub mod knobs;
pub mod lease;
pub mod metrics;
pub mod rotate;
pub mod schedule;
pub mod serve;
pub mod upstream;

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

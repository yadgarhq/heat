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
//! when a pass is due, and [`metrics`] holds its counters and gauges. Stage H3
//! adds [`lease::db`], the `heat-db` client that implements the trait.

#![forbid(unsafe_code)]

pub mod health;
pub mod job;
pub mod knobs;
pub mod lease;
pub mod metrics;
pub mod pacing;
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

/// The client of `yadgar.memoryapi.v1.MemoryService` (build.rs, pass 2). No
/// server is generated. The only other client is [`heatdb_api`]'s.
#[allow(clippy::all)]
pub mod api {
    include!(concat!(env!("OUT_DIR"), "/client/yadgar.memoryapi.v1.rs"));
}

/// The client of `yadgar.heatdb.v1.HeatDbService`, heat's lease store (stage
/// H3; build.rs, pass 2). No server is generated.
#[allow(clippy::all)]
pub mod heatdb_api {
    include!(concat!(env!("OUT_DIR"), "/client/yadgar.heatdb.v1.rs"));
}

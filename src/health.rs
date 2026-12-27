//! The only services heat serves (H1): `grpc.health.v1.Health` and gRPC
//! reflection.
//!
//! **REFLECTION KNOWS HEALTH'S DESCRIPTORS AND NO OTHER.** heat calls
//! `yadgar.memoryapi.v1.MemoryService` and serves it not, so its descriptors
//! are never registered: a reflection client lists `grpc.health.v1.Health`
//! and the reflection service itself, and nothing else
//! (`tests/health.rs`).
//!
//! **SERVING FROM THE FIRST REQUEST.** heat holds no engine and gates on no
//! upstream (D69; the dial to `memory` is lazy, ADR-0532), so a heat that
//! listens is a heat that serves. The overall status (`""`) and
//! `grpc.health.v1.Health` both answer `SERVING`.

use tonic::service::Routes;

/// The health and reflection services, as the routes the server serves.
///
/// # Errors
///
/// The reflection service refuses a descriptor set it cannot decode. The set
/// is tonic-health's own, compiled in, so this fails only on a broken build.
pub async fn routes() -> Result<Routes, tonic_reflection::server::Error> {
    let (reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_service_status("", tonic_health::ServingStatus::Serving)
        .await;
    reporter
        .set_serving::<tonic_health::pb::health_server::HealthServer<
            tonic_health::server::HealthService,
        >>()
        .await;
    let reflection = tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET)
        .build_v1()?;
    Ok(Routes::new(health).add_service(reflection))
}

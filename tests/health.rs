//! Stage H1 of `plans/the-background-modules.md` (yadgarhq/docs), criterion 2:
//! given every knob set, heat serves `grpc.health.v1.Health` as `SERVING`, and
//! reflection lists no other service.
//!
//! The REAL binary, booted through the harness in `support`, answers over
//! loopback. Reflection lists exactly two names: Health, and the reflection
//! service itself, which every reflection server lists. It never lists
//! `yadgar.memoryapi.v1.MemoryService`, which heat calls and does not serve.

mod support;

use support::{cleartext_env, Booted};
use tokio_stream::StreamExt;
use tonic_health::pb::health_check_response::ServingStatus;
use tonic_health::pb::health_client::HealthClient;
use tonic_health::pb::HealthCheckRequest;
use tonic_reflection::pb::v1::server_reflection_client::ServerReflectionClient;
use tonic_reflection::pb::v1::server_reflection_request::MessageRequest;
use tonic_reflection::pb::v1::server_reflection_response::MessageResponse;
use tonic_reflection::pb::v1::ServerReflectionRequest;

async fn channel(addr: std::net::SocketAddr) -> tonic::transport::Channel {
    tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .expect("a loopback URI")
        .connect()
        .await
        .unwrap_or_else(|e| panic!("heat must accept a connection on {addr}: {e}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn health_is_serving_for_the_server_and_for_the_health_service() {
    let mut booted = Booted::start(&cleartext_env());
    let addr = booted.wait_until_listening();
    let mut client = HealthClient::new(channel(addr).await);

    for service in ["", "grpc.health.v1.Health"] {
        let status = client
            .check(HealthCheckRequest {
                service: service.to_string(),
            })
            .await
            .unwrap_or_else(|e| panic!("Check({service:?}) must answer: {e}"))
            .into_inner()
            .status;
        assert_eq!(
            status,
            ServingStatus::Serving as i32,
            "Check({service:?}) must be SERVING"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reflection_lists_health_and_itself_and_nothing_else() {
    let mut booted = Booted::start(&cleartext_env());
    let addr = booted.wait_until_listening();
    let mut client = ServerReflectionClient::new(channel(addr).await);

    let request = ServerReflectionRequest {
        host: String::new(),
        message_request: Some(MessageRequest::ListServices(String::new())),
    };
    let mut responses = client
        .server_reflection_info(tokio_stream::iter([request]))
        .await
        .expect("reflection must answer")
        .into_inner();
    let response = responses
        .next()
        .await
        .expect("one response")
        .expect("the response is not an error");

    let Some(MessageResponse::ListServicesResponse(list)) = response.message_response else {
        panic!("ListServices must answer with a service list");
    };
    let mut names: Vec<String> = list.service.into_iter().map(|s| s.name).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "grpc.health.v1.Health".to_string(),
            "grpc.reflection.v1.ServerReflection".to_string(),
        ]
    );
}

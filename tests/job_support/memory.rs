//! The stub `memory`: serves `ListHeatTargets` and `AdjustHeat` over a
//! loopback gRPC listener and records every call.
//!
//! It holds a small store, one row per id, so a test can see what a call did
//! to a row (`heat`, `version`, the claim keys), the seeded rows included.
//! Pages are keyset on id, with memoryapi's bounds: a page size of 0 gives
//! 500, above 1,000 gives 1,000.
//!
//! **EVERY REFUSAL MESSAGE NAMES THE ID**, as a real store's message can. The
//! captured-subscriber test (#1247) then fails if the job logs a status.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio_stream::wrappers::TcpListenerStream;
use tonic::codegen::{http, BoxFuture, Service};
use tonic::server::{Grpc, NamedService, UnaryService};
use tonic::{Code, Request, Response, Status};
use tonic_prost::ProstCodec;
use yadgar_heat::messages::yadgar::common::v1::Scope;
use yadgar_heat::messages::yadgar::memoryapi::v1::{
    AdjustHeatRequest, AdjustHeatResponse, HeatTarget, ListHeatTargetsRequest,
    ListHeatTargetsResponse,
};

const SERVICE: &str = "yadgar.memoryapi.v1.MemoryService";

/// One stored memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub scope: Scope,
    pub heat: f64,
    pub version: u64,
    pub keys: Vec<String>,
    pub seeded: bool,
}

/// One recorded `AdjustHeat` call: the request and its `grpc-timeout` header.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub request: AdjustHeatRequest,
    pub grpc_timeout: Option<String>,
}

/// What the stub does instead of answering OK.
#[derive(Debug, Default)]
pub struct Behaviour {
    /// Ids answered `FAILED_PRECONDITION` (a seeded refusal, seeds SD-M2).
    pub refuse: HashSet<String>,
    /// Ids answered `NOT_FOUND`.
    pub gone: HashSet<String>,
    /// The n-th `AdjustHeat` call (1-based, counted over the stub's life)
    /// answers this code, once.
    pub fail_nth: Option<(usize, Code)>,
    /// Every `AdjustHeat` call answers this code.
    pub always: Option<Code>,
    /// Every `ListHeatTargets` call answers this code.
    pub list_always: Option<Code>,
    /// Every `AdjustHeat` call waits this long before it answers.
    pub hold: Option<Duration>,
    /// After this many `AdjustHeat` calls, every further call never answers.
    pub hang_after: Option<usize>,
    /// Each `AdjustHeat` call moves this clock 100 ms forward, so a pass takes
    /// time on the test's clock.
    pub move_clock: Option<super::TestClock>,
}

/// The stub's state, shared by the server and the test.
#[derive(Debug, Default)]
pub struct StubMemory {
    pub rows: Mutex<BTreeMap<String, Row>>,
    pub calls: Mutex<Vec<Call>>,
    pub lists: Mutex<Vec<ListHeatTargetsRequest>>,
    pub behaviour: Mutex<Behaviour>,
}

/// The id of the `i`-th test memory. Zero-padded, so id order is `i` order.
pub fn id(i: usize) -> String {
    format!("yadgar:memory:0193a000-0000-7000-8000-{i:012}")
}

/// The scope the enumeration returns for the `i`-th memory.
pub fn scope(i: usize) -> Scope {
    Scope {
        user_id: format!("yadgar:user:u{}", i % 3),
        project_id: if i.is_multiple_of(2) {
            String::new()
        } else {
            format!("yadgar:project:p{}", i % 5)
        },
        ..Scope::default()
    }
}

/// A running stub and the port it listens on.
#[derive(Clone)]
pub struct Stub {
    pub state: Arc<StubMemory>,
    pub addr: SocketAddr,
}

impl Stub {
    /// A stub holding `n` live, non-seeded memories, serving on loopback.
    pub async fn start(n: usize) -> Self {
        let state = Arc::new(StubMemory::default());
        {
            let mut rows = state.rows.lock().unwrap();
            for i in 0..n {
                rows.insert(id(i), Row::live(scope(i)));
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let service = Server(Arc::clone(&state));
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        Self { state, addr }
    }

    /// heat's channel to this stub, cleartext, with a request timeout of 14 s.
    pub async fn channel(&self) -> tonic::transport::Channel {
        yadgar_heat::upstream::connect("127.0.0.1", self.addr.port(), None, Duration::from_secs(14))
            .await
            .expect("a cleartext dial is lazy and hands back a channel")
    }

    /// Every recorded `AdjustHeat` call, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.state.calls.lock().unwrap().clone()
    }

    /// Every recorded `ListHeatTargets` request, in order.
    pub fn lists(&self) -> Vec<ListHeatTargetsRequest> {
        self.state.lists.lock().unwrap().clone()
    }

    /// Change what the stub does.
    pub fn behave(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.state.behaviour.lock().unwrap());
    }

    /// One stored row.
    pub fn row(&self, id: &str) -> Option<Row> {
        self.state.rows.lock().unwrap().get(id).cloned()
    }

    /// Store a seeded row, which the enumeration does not return.
    pub fn insert_seeded(&self, id: &str, scope: Scope) {
        let mut row = Row::live(scope);
        row.seeded = true;
        self.state.rows.lock().unwrap().insert(id.to_owned(), row);
    }
}

impl Row {
    fn live(scope: Scope) -> Self {
        Self {
            scope,
            heat: 1.0,
            version: 1,
            keys: Vec::new(),
            seeded: false,
        }
    }
}

impl StubMemory {
    fn list(&self, req: ListHeatTargetsRequest) -> Result<ListHeatTargetsResponse, Status> {
        self.lists.lock().unwrap().push(req.clone());
        if let Some(code) = self.behaviour.lock().unwrap().list_always {
            return Err(Status::new(code, "the stub refuses ListHeatTargets"));
        }
        let size = match req.page_size {
            0 => 500,
            n if n < 0 => return Err(Status::invalid_argument("negative page_size")),
            n => usize::try_from(n.min(1_000)).unwrap(),
        };
        let rows = self.rows.lock().unwrap();
        let mut live = rows
            .iter()
            .filter(|(id, row)| !row.seeded && id.as_str() > req.page_token.as_str());
        let targets: Vec<HeatTarget> = live
            .by_ref()
            .take(size)
            .map(|(id, row)| HeatTarget {
                id: id.clone(),
                scope: Some(row.scope.clone()),
            })
            .collect();
        let more = live.next().is_some();
        let next_page_token = match targets.last() {
            Some(last) if more => last.id.clone(),
            _ => String::new(),
        };
        Ok(ListHeatTargetsResponse {
            targets,
            next_page_token,
        })
    }

    async fn adjust(&self, req: Request<AdjustHeatRequest>) -> Result<AdjustHeatResponse, Status> {
        let grpc_timeout = req
            .metadata()
            .get("grpc-timeout")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let req = req.into_inner();
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(Call {
                request: req.clone(),
                grpc_timeout,
            });
            calls.len()
        };
        let (hold, hang) = {
            let b = self.behaviour.lock().unwrap();
            if let Some(clock) = &b.move_clock {
                clock.advance(Duration::from_millis(100));
            }
            (b.hold, b.hang_after.is_some_and(|after| n > after))
        };
        if hang {
            std::future::pending::<()>().await;
        }
        if let Some(hold) = hold {
            tokio::time::sleep(hold).await;
        }
        if let Some(status) = self.refusal(n, &req.id) {
            return Err(status);
        }
        let mut rows = self.rows.lock().unwrap();
        let Some(row) = rows.get_mut(&req.id) else {
            return Err(Status::not_found(format!("memory {} is not found", req.id)));
        };
        if row.seeded {
            return Err(Status::failed_precondition(format!(
                "SEEDED_READ_ONLY: memory {} is seeded",
                req.id
            )));
        }
        let key = req.idempotency.map(|i| i.key).unwrap_or_default();
        if !row.keys.contains(&key) {
            row.heat = row.heat * req.decay + req.delta;
            row.version += 1;
            row.keys.push(key);
        }
        Ok(AdjustHeatResponse { heat: row.heat })
    }

    fn refusal(&self, n: usize, id: &str) -> Option<Status> {
        let mut b = self.behaviour.lock().unwrap();
        if let Some(code) = b.always {
            return Some(Status::new(code, format!("the stub refuses {id}")));
        }
        if let Some((nth, code)) = b.fail_nth {
            if nth == n {
                b.fail_nth = None;
                return Some(Status::new(
                    code,
                    format!("the stub fails call {n} on {id}"),
                ));
            }
        }
        if b.refuse.contains(id) {
            return Some(Status::failed_precondition(format!(
                "SEEDED_READ_ONLY: memory {id} is seeded"
            )));
        }
        if b.gone.contains(id) {
            return Some(Status::not_found(format!("memory {id} is not found")));
        }
        None
    }
}

/// The hand-written `MemoryService` route table: two paths.
#[derive(Clone)]
struct Server(Arc<StubMemory>);

impl NamedService for Server {
    const NAME: &'static str = SERVICE;
}

struct List(Arc<StubMemory>);

impl UnaryService<ListHeatTargetsRequest> for List {
    type Response = ListHeatTargetsResponse;
    type Future = BoxFuture<Response<Self::Response>, Status>;

    fn call(&mut self, request: Request<ListHeatTargetsRequest>) -> Self::Future {
        let state = Arc::clone(&self.0);
        Box::pin(async move { state.list(request.into_inner()).map(Response::new) })
    }
}

struct Adjust(Arc<StubMemory>);

impl UnaryService<AdjustHeatRequest> for Adjust {
    type Response = AdjustHeatResponse;
    type Future = BoxFuture<Response<Self::Response>, Status>;

    fn call(&mut self, request: Request<AdjustHeatRequest>) -> Self::Future {
        let state = Arc::clone(&self.0);
        Box::pin(async move { state.adjust(request).await.map(Response::new) })
    }
}

impl<B> Service<http::Request<B>> for Server
where
    B: tonic::codegen::Body + Send + 'static,
    B::Error: Into<tonic::codegen::StdError> + Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<B>) -> Self::Future {
        let state = Arc::clone(&self.0);
        match req.uri().path() {
            "/yadgar.memoryapi.v1.MemoryService/ListHeatTargets" => Box::pin(async move {
                let mut grpc = Grpc::new(ProstCodec::default());
                Ok(grpc.unary(List(state), req).await)
            }),
            "/yadgar.memoryapi.v1.MemoryService/AdjustHeat" => Box::pin(async move {
                let mut grpc = Grpc::new(ProstCodec::default());
                Ok(grpc.unary(Adjust(state), req).await)
            }),
            _ => Box::pin(async move { Ok(Status::unimplemented("not in the stub").into_http()) }),
        }
    }
}

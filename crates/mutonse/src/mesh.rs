//! gRPC server, client, and Object Mesh synchronization for `mutonse`.

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::{BroadcastStream, TcpListenerStream};
use tokio_stream::{Stream, StreamExt};
use tonic::{Request, Response, Status};

use crate::pb;
use crate::value::Value;
use crate::{Engine, ENGINE_VERSION};

use pb::muton_plugin_client::MutonPluginClient;
use pb::muton_plugin_server::{MutonPlugin, MutonPluginServer};
use pb::mutonse_mesh_client::MutonseMeshClient;
use pb::mutonse_mesh_server::{MutonseMesh, MutonseMeshServer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    pub service_name: String,
    pub endpoint: String,
    pub owner_engine_id: String,
    pub unregister: bool,
}

#[derive(Debug, Clone)]
pub enum MeshUpdate {
    Object {
        origin_engine_id: String,
        path: String,
        value: Option<Value>,
        is_shared: bool,
        is_delete: bool,
        hlc: u64,
        freeze_op: u32,
    },
    Service(ServiceInfo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub engine_id: String,
    pub endpoint: String,
}

pub fn value_to_proto(v: &Value) -> pb::ValueProto {
    let kind = match v {
        Value::Int(n) => pb::value_proto::Kind::IntVal(*n),
        Value::Float(f) => pb::value_proto::Kind::FloatVal(*f),
        Value::String(s) => pb::value_proto::Kind::StringVal(s.to_string()),
        Value::Bool(b) => pb::value_proto::Kind::BoolVal(*b),
        // ADR-011: ValueProto.null_val is reserved exclusively for internal Void representation
        Value::Void => pb::value_proto::Kind::NullVal(true),
        Value::Array(items) => pb::value_proto::Kind::ArrayVal(pb::ValueList {
            items: items.iter().map(value_to_proto).collect(),
        }),
        Value::Byte(b) => pb::value_proto::Kind::ByteVal(u32::from(*b)),
        Value::Bytes(items) => pb::value_proto::Kind::BytesVal(items.to_vec()),
    };
    pb::ValueProto { kind: Some(kind) }
}

/// Fails on a kind of value added by a later version, instead of losing it silently.
pub fn proto_to_value(p: &pb::ValueProto) -> Result<Value, String> {
    Ok(match &p.kind {
        Some(pb::value_proto::Kind::IntVal(n)) => Value::Int(*n),
        Some(pb::value_proto::Kind::FloatVal(f)) => Value::Float(*f),
        Some(pb::value_proto::Kind::StringVal(s)) => Value::str(s.clone()),
        Some(pb::value_proto::Kind::BoolVal(b)) => Value::Bool(*b),
        Some(pb::value_proto::Kind::NullVal(_)) => Value::Void,
        Some(pb::value_proto::Kind::ArrayVal(list)) => {
            Value::array(list.items.iter().map(proto_to_value).collect::<Result<_, _>>()?)
        }
        Some(pb::value_proto::Kind::ByteVal(n)) => Value::Byte(
            u8::try_from(*n).map_err(|_| format!("received a byte with the value {n}"))?,
        ),
        Some(pb::value_proto::Kind::BytesVal(items)) => Value::bytes(items.clone()),
        None => return Err("received a value of a kind this version does not know".to_string()),
    })
}

/// Metadata that tells the other side that this side reads `byte` and `byte[]` (ADR-028 2.9).
/// Versions before 0.4.1 would read them as nothing, so bytes are only sent where it is present.
const READS_BYTES: &str = "muton-reads-bytes";

/// A request that says what this version can read in the answer.
pub fn request<T>(message: T) -> Request<T> {
    let mut req = Request::new(message);
    req.metadata_mut()
        .insert(READS_BYTES, tonic::metadata::MetadataValue::from_static("1"));
    req
}

const PEER_TOO_OLD: &str = "the other side is older than v0.4.1 and cannot receive byte or byte[]";

fn reads_bytes<T>(req: &Request<T>) -> bool {
    req.metadata().contains_key(READS_BYTES)
}

fn answer_call(
    engine: &Engine,
    request: Request<pb::CallMessageRequest>,
) -> Result<pb::CallMessageResponse, Status> {
    // Peers call public objects without a token; a token that is present must be valid.
    let caller = if request.metadata().contains_key("authorization") {
        authenticate_admin(engine, request.metadata())?;
        RemoteCaller::Admin
    } else {
        RemoteCaller::Peer
    };
    let can_read = reads_bytes(&request);
    let req = request.into_inner();
    let result = req
        .args
        .iter()
        .map(proto_to_value)
        .collect::<Result<Vec<_>, _>>()
        .and_then(|args| {
            run_script(|| engine.handle_remote_call(caller, &req.target_path, &req.selector, &args))
        })
        .and_then(|val| {
            if val.has_bytes() && !can_read {
                return Err(PEER_TOO_OLD.to_string());
            }
            Ok(value_to_proto(&val))
        });
    Ok(match result {
        Ok(val) => pb::CallMessageResponse { ok: true, result: Some(val), error: String::new() },
        Err(error) => pb::CallMessageResponse { ok: false, result: None, error },
    })
}

/// Log that a peer does not get `path`, which it would otherwise read as nothing.
fn log_withheld(engine: &Engine, path: &str) {
    engine.log_event(
        crate::event_log::LogLevel::Warn,
        "mesh",
        format!("'{path}' was not sent: {PEER_TOO_OLD}"),
    );
}

/// Before sending bytes, make sure that the engine at the other end reads them. Plugins have no
/// handshake and are trusted to be built with a current `mutonse.proto`.
async fn check_peer_reads_bytes(
    channel: tonic::transport::Channel,
    client_engine_id: &str,
) -> Result<(), String> {
    let answer = MutonseMeshClient::new(channel)
        .handshake(request(pb::HandshakeRequest { client_engine_id: client_engine_id.to_string() }))
        .await;
    match answer {
        Ok(resp) if !version_reads_bytes(&resp.get_ref().version) => Err(PEER_TOO_OLD.to_string()),
        Ok(_) => Ok(()),
        Err(status) if status.code() == tonic::Code::Unimplemented => Ok(()),
        Err(status) => Err(format!("handshake failed: {status}")),
    }
}

fn version_reads_bytes(version: &str) -> bool {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse::<u64>().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    (next(), next(), next()) >= (0, 4, 1)
}

/// Who sent a `CallMessage` RPC.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteCaller {
    /// Presented the admin bearer token.
    Admin,
    /// Presented no token: may only use what the engine makes public (ADR-006).
    Peer,
}

#[derive(Clone)]
struct MeshService {
    engine: Arc<Engine>,
}

#[tonic::async_trait]
impl MutonPlugin for MeshService {
    async fn call_message(
        &self,
        request: Request<pb::CallMessageRequest>,
    ) -> Result<Response<pb::CallMessageResponse>, Status> {
        answer_call(&self.engine, request).map(Response::new)
    }
}

/// Run script code from an RPC handler. A script can run for a long time or forever, so the worker
/// thread is handed back first: otherwise the engine might not notice a stop request meanwhile.
fn run_script<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

#[tonic::async_trait]
impl MutonseMesh for MeshService {
    async fn handshake(
        &self,
        _request: Request<pb::HandshakeRequest>,
    ) -> Result<Response<pb::HandshakeResponse>, Status> {
        let services = self
            .engine
            .known_services()
            .into_iter()
            .map(|s| pb::ServiceEntry {
                service_name: s.service_name,
                endpoint: s.endpoint,
                owner_engine_id: s.owner_engine_id,
                unregister: false,
            })
            .collect();
        Ok(Response::new(pb::HandshakeResponse {
            engine_id: self.engine.id.clone(),
            version: ENGINE_VERSION.to_string(),
            services,
        }))
    }

    async fn get_public_objects(
        &self,
        request: Request<pb::GetPublicRequest>,
    ) -> Result<Response<pb::ObjectSnapshot>, Status> {
        let can_read = reads_bytes(&request);
        let prefix = request.into_inner().namespace_prefix;
        let entries = self
            .engine
            .public_snapshot(&prefix)
            .into_iter()
            .filter(|(path, value)| {
                let send = can_read || !value.has_bytes();
                if !send {
                    log_withheld(&self.engine, path);
                }
                send
            })
            .map(|(path, value)| {
                let is_shared = self.engine.is_shared(&path);
                let hlc = self.engine.hlc_of(&path);
                pb::ObjectEntry {
                    path,
                    value: Some(value_to_proto(&value)),
                    is_shared,
                    hlc,
                }
            })
            .collect();

        Ok(Response::new(pb::ObjectSnapshot {
            engine_id: self.engine.id.clone(),
            entries,
        }))
    }

    async fn put_object(
        &self,
        request: Request<pb::PutObjectRequest>,
    ) -> Result<Response<pb::PutObjectResponse>, Status> {
        let req = request.into_inner();
        let value = match req.value.as_ref().map(proto_to_value).transpose() {
            Ok(value) => value,
            Err(error) => return Ok(Response::new(pb::PutObjectResponse { ok: false, error })),
        };
        if !req.is_delete && req.freeze_op == 0 && value.is_none() {
            return Ok(Response::new(pb::PutObjectResponse {
                ok: false,
                error: "missing value".to_string(),
            }));
        }
        match self.engine.apply_remote_put(
            &req.sender_engine_id,
            &req.path,
            value,
            req.hlc,
            req.expected_etag,
            req.is_delete,
            req.freeze_op,
        ) {
            Ok(()) => Ok(Response::new(pb::PutObjectResponse {
                ok: true,
                error: String::new(),
            })),
            Err(err) => Ok(Response::new(pb::PutObjectResponse {
                ok: false,
                error: err,
            })),
        }
    }

    type JoinMeshStream = Pin<Box<dyn Stream<Item = Result<pb::MeshEvent, Status>> + Send>>;

    async fn join_mesh(
        &self,
        request: Request<pb::JoinMeshRequest>,
    ) -> Result<Response<Self::JoinMeshStream>, Status> {
        let can_read = reads_bytes(&request);
        let engine = Arc::clone(&self.engine);
        let req = request.into_inner();
        let client_id = req.client_engine_id;
        let prefix = req.namespace_prefix;
        let prefix_dot = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}.")
        };

        let rx = self.engine.subscribe_mesh();
        let stream = BroadcastStream::new(rx).filter_map(move |item| {
            let Ok(update) = item else {
                return None;
            };
            match update {
                MeshUpdate::Object {
                    origin_engine_id,
                    path,
                    value,
                    is_shared,
                    is_delete,
                    hlc,
                    freeze_op,
                } => {
                    if origin_engine_id == client_id {
                        return None;
                    }
                    if !prefix.is_empty() && path != prefix && !path.starts_with(&prefix_dot) {
                        return None;
                    }
                    if !can_read && value.as_ref().is_some_and(Value::has_bytes) {
                        log_withheld(&engine, &path);
                        return None;
                    }
                    Some(Ok(pb::MeshEvent {
                        origin_engine_id,
                        path,
                        value: value.as_ref().map(value_to_proto),
                        service: None,
                        is_shared,
                        is_delete,
                        hlc,
                        freeze_op,
                    }))
                }
                MeshUpdate::Service(svc) => {
                    if svc.owner_engine_id == client_id {
                        return None;
                    }
                    Some(Ok(pb::MeshEvent {
                        origin_engine_id: svc.owner_engine_id.clone(),
                        path: String::new(),
                        value: None,
                        service: Some(pb::ServiceEntry {
                            service_name: svc.service_name,
                            endpoint: svc.endpoint,
                            owner_engine_id: svc.owner_engine_id,
                            unregister: svc.unregister,
                        }),
                        is_shared: false,
                        is_delete: false,
                        hlc: 0,
                        freeze_op: 0,
                    }))
                }
            }
        });

        Ok(Response::new(Box::pin(stream)))
    }

    async fn call_message(
        &self,
        request: Request<pb::CallMessageRequest>,
    ) -> Result<Response<pb::CallMessageResponse>, Status> {
        answer_call(&self.engine, request).map(Response::new)
    }

    async fn announce_service(
        &self,
        request: Request<pb::ServiceEntry>,
    ) -> Result<Response<pb::PutObjectResponse>, Status> {
        let entry = request.into_inner();
        self.engine.learn_remote_service(ServiceInfo {
            service_name: entry.service_name,
            endpoint: entry.endpoint,
            owner_engine_id: entry.owner_engine_id,
            unregister: entry.unregister,
        });
        Ok(Response::new(pb::PutObjectResponse {
            ok: true,
            error: String::new(),
        }))
    }

    async fn leave_peer(
        &self,
        request: Request<pb::LeavePeerRequest>,
    ) -> Result<Response<pb::PutObjectResponse>, Status> {
        // Hook for future Phase 3 (v0.8.0) mTLS / peer signature verification.
        let req = request.into_inner();
        if !req.leaving_engine_id.is_empty() {
            self.engine.log_event(
                crate::event_log::LogLevel::Info,
                "mesh",
                format!("received LeavePeer from mutonse.{}", req.leaving_engine_id),
            );
            self.engine.on_peer_disconnected(&req.leaving_engine_id);
        }
        Ok(Response::new(pb::PutObjectResponse {
            ok: true,
            error: String::new(),
        }))
    }

    async fn exec_snippet(
        &self,
        request: Request<pb::ExecSnippetRequest>,
    ) -> Result<Response<pb::ExecSnippetResponse>, Status> {
        let _principal = authenticate_admin(&self.engine, request.metadata())?;
        let can_read = reads_bytes(&request);
        let req = request.into_inner();
        let res = run_script(|| {
            if req.oneshot {
                self.engine.run_source_oneshot(&req.source)
            } else if req.interactive {
                self.engine.run_interactive(&req.source)
            } else {
                self.engine.run_source(&req.source)
            }
        });
        match res {
            Ok(out) => {
                let (anon_path, anon_val) = match out.anonymous_result {
                    // An older client only prints the value.
                    Some((p, v)) if !can_read && v.has_bytes() => {
                        (p, Some(value_to_proto(&Value::str(v.to_string()))))
                    }
                    Some((p, v)) => (p, Some(value_to_proto(&v))),
                    None => (String::new(), None),
                };
                Ok(Response::new(pb::ExecSnippetResponse {
                    ok: true,
                    stdout: out.stdout,
                    stderr: out.stderr,
                    anonymous_path: anon_path,
                    anonymous_value: anon_val,
                    error: String::new(),
                    oneshot: req.oneshot,
                    exit_code: out.exit_code.unwrap_or(0) as u32,
                }))
            }
            Err(err) => Ok(Response::new(pb::ExecSnippetResponse {
                ok: false,
                stdout: String::new(),
                stderr: String::new(),
                anonymous_path: String::new(),
                anonymous_value: None,
                error: err.to_string(),
                oneshot: req.oneshot,
                exit_code: 0,
            })),
        }
    }

    async fn exec_command(
        &self,
        request: Request<pb::ExecCommandRequest>,
    ) -> Result<Response<pb::ExecCommandResponse>, Status> {
        let _principal = authenticate_admin(&self.engine, request.metadata())?;
        let req = request.into_inner();
        match self.engine.execute_admin_command(&req.command).await {
            Ok(output) => Ok(Response::new(pb::ExecCommandResponse {
                ok: true,
                output,
                error: String::new(),
            })),
            Err(error) => Ok(Response::new(pb::ExecCommandResponse {
                ok: false,
                output: String::new(),
                error,
            })),
        }
    }
}

fn authenticate_admin(
    engine: &Engine,
    metadata: &tonic::metadata::MetadataMap,
) -> Result<crate::auth::Principal, Status> {
    let header = match metadata.get("authorization").and_then(|v| v.to_str().ok()) {
        Some(h) => h,
        None => {
            engine.log_event(
                crate::event_log::LogLevel::Warn,
                "auth",
                "rejected unauthenticated RPC (missing authorization header)",
            );
            return Err(Status::permission_denied(
                "unauthorized: admin bearer token required (set MUTON_ADMIN_TOKEN or --token)",
            ));
        }
    };
    let token = match header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))
    {
        Some(t) => t,
        None => {
            engine.log_event(
                crate::event_log::LogLevel::Warn,
                "auth",
                "rejected RPC with non-Bearer authorization header",
            );
            return Err(Status::permission_denied(
                "unauthorized: expected Bearer token",
            ));
        }
    };
    match engine.verify_admin_token(token) {
        Some(principal) => {
            engine.log_event(
                crate::event_log::LogLevel::Debug,
                "auth",
                format!("authenticated principal={}", principal.id),
            );
            Ok(principal)
        }
        None => {
            engine.log_event(
                crate::event_log::LogLevel::Warn,
                "auth",
                "rejected RPC with invalid admin bearer token",
            );
            Err(Status::permission_denied(
                "unauthorized: invalid admin token",
            ))
        }
    }
}

fn registry_dir() -> PathBuf {
    std::env::temp_dir().join("mutonse_registry")
}

fn service_mesh_dir() -> PathBuf {
    std::env::temp_dir().join("mutonse_services")
}

/// Register a local `mutonse` engine ID -> gRPC endpoint for discovery by `:connect mutonse.<id>`.
pub fn register_local_endpoint(engine_id: &str, endpoint: &str) {
    let dir = registry_dir();
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::write(dir.join(format!("{engine_id}.endpoint")), endpoint);
    }
}

/// Remove a local `mutonse` engine ID endpoint file on shutdown so stale files do not linger.
pub fn unregister_local_endpoint(engine_id: &str) {
    let _ = fs::remove_file(registry_dir().join(format!("{engine_id}.endpoint")));
}

/// Register a gRPC plugin service into the Service Mesh registry (e.g. `ext.curl` -> `http://127.0.0.1:50052`).
pub fn register_service(service_name: &str, endpoint: &str) {
    let dir = service_mesh_dir();
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::write(dir.join(format!("{service_name}.service")), endpoint);
    }
}

/// Unregister a gRPC plugin service from the Service Mesh registry.
pub fn unregister_service(service_name: &str) {
    let _ = fs::remove_file(service_mesh_dir().join(format!("{service_name}.service")));
}

/// Resolve a gRPC plugin service name from the Service Mesh registry.
pub fn resolve_service(service_name: &str) -> Option<String> {
    let file = service_mesh_dir().join(format!("{service_name}.service"));
    fs::read_to_string(&file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// List all services currently registered in the local Service Mesh registry.
pub fn list_services() -> Vec<(String, String)> {
    let dir = service_mesh_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("service") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if let Ok(ep) = fs::read_to_string(&path) {
                    let ep = ep.trim().to_string();
                    if !ep.is_empty() {
                        out.push((stem.to_string(), ep));
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// Prefix used for default local `muton_se` IPC pipes (`pipe://muton_se_<id>`).
pub const PIPE_NAME_PREFIX: &str = "muton_se_";

/// Format the default local pipe endpoint for an engine ID (`pipe://muton_se_<id>`).
pub fn default_pipe_endpoint(engine_id: &str) -> String {
    format!("pipe://{PIPE_NAME_PREFIX}{engine_id}")
}

/// Return `true` if `endpoint` refers to a local Named Pipe or Unix Domain Socket.
pub fn is_pipe_endpoint(endpoint: &str) -> bool {
    endpoint.starts_with("pipe://")
        || endpoint.starts_with(r"\\.\pipe\")
        || endpoint.starts_with("unix://")
}

/// Normalize any pipe syntax (`pipe://name`, `\\.\pipe\name`, `unix:///path`) into a display endpoint.
pub fn normalize_pipe_endpoint(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\.\pipe\") {
        format!("pipe://{rest}")
    } else {
        raw.to_string()
    }
}

#[cfg(windows)]
fn pipe_os_path(endpoint: &str) -> String {
    if endpoint.starts_with(r"\\.\pipe\") {
        endpoint.to_string()
    } else if let Some(name) = endpoint.strip_prefix("pipe://") {
        format!(r"\\.\pipe\{name}")
    } else if let Some(path) = endpoint.strip_prefix("unix://") {
        format!(r"\\.\pipe\{}", path.trim_start_matches('/'))
    } else {
        format!(r"\\.\pipe\{endpoint}")
    }
}

#[cfg(unix)]
fn pipe_os_path(endpoint: &str) -> PathBuf {
    if let Some(path) = endpoint.strip_prefix("unix://") {
        PathBuf::from(path)
    } else if let Some(name) = endpoint.strip_prefix("pipe://") {
        std::env::temp_dir().join(format!("{name}.sock"))
    } else {
        std::env::temp_dir().join(format!("{endpoint}.sock"))
    }
}

/// List the engine IDs of all locally listening `muton_se` pipes (`pipe://muton_se_<id>`).
pub fn list_local_pipe_ids() -> Vec<String> {
    let mut ids = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(entries) = fs::read_dir(r"\\.\pipe\") {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if let Some(id) = name.strip_prefix(PIPE_NAME_PREFIX) {
                        if !id.is_empty() {
                            ids.push(id.to_string());
                        }
                    }
                }
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(entries) = fs::read_dir(std::env::temp_dir()) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if let Some(rest) = name.strip_prefix(PIPE_NAME_PREFIX) {
                        if let Some(id) = rest.strip_suffix(".sock") {
                            if !id.is_empty() {
                                ids.push(id.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// Resolve an explicit URL (`http://...`, `pipe://...`, `\\.\pipe\...`, `host:port`)
/// or an engine ID (`<id>` / `mutonse.<id>`).
pub fn resolve_endpoint(target: &str) -> Result<String, String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        return Ok(target.to_string());
    }
    if is_pipe_endpoint(target) {
        return Ok(normalize_pipe_endpoint(target));
    }
    if target.contains(':') && !target.contains("://") {
        return Ok(format!("http://{target}"));
    }
    let engine_id = target.strip_prefix("mutonse.").unwrap_or(target);
    // 1. Prefer an active local `pipe://muton_se_<id>` pipe if present
    if list_local_pipe_ids().iter().any(|id| id == engine_id) {
        return Ok(default_pipe_endpoint(engine_id));
    }
    // 2. Fall back to the local registry endpoint file (e.g. TCP `--listen`)
    let file = registry_dir().join(format!("{engine_id}.endpoint"));
    fs::read_to_string(&file)
        .map(|s| s.trim().to_string())
        .map_err(|_| {
            format!(
                "muton_se '{engine_id}' not found (run `muton_cli ps` to list active local instances, or pass `http://<host>:<port>`)"
            )
        })
}

/// Connect a `tonic::transport::Channel` to either a TCP HTTP/2 endpoint or a local Pipe/UDS endpoint.
pub async fn connect_channel(endpoint: &str) -> Result<tonic::transport::Channel, String> {
    if is_pipe_endpoint(endpoint) {
        #[cfg(windows)]
        {
            let os_path = pipe_os_path(endpoint);
            return tonic::transport::Endpoint::try_from("http://[::]:50051")
                .map_err(|e| format!("invalid pipe transport URI: {e}"))?
                .connect_with_connector(tower::service_fn(move |_: tonic::transport::Uri| {
                    let path = os_path.clone();
                    async move {
                        let mut attempts = 0u32;
                        loop {
                            match tokio::net::windows::named_pipe::ClientOptions::new().open(&path)
                            {
                                Ok(client) => return Ok(hyper_util::rt::TokioIo::new(client)),
                                Err(e) if e.raw_os_error() == Some(231) && attempts < 50 => {
                                    attempts += 1;
                                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                }))
                .await
                .map_err(|e| format!("failed to connect to pipe '{endpoint}': {e}"));
        }
        #[cfg(unix)]
        {
            let os_path = pipe_os_path(endpoint);
            return tonic::transport::Endpoint::try_from("http://[::]:50051")
                .map_err(|e| format!("invalid unix transport URI: {e}"))?
                .connect_with_connector(tower::service_fn(move |_: tonic::transport::Uri| {
                    let path = os_path.clone();
                    async move {
                        let stream = tokio::net::UnixStream::connect(&path).await?;
                        Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
                    }
                }))
                .await
                .map_err(|e| format!("failed to connect to unix socket '{endpoint}': {e}"));
        }
    }

    tonic::transport::Endpoint::new(endpoint.to_string())
        .map_err(|e| format!("invalid endpoint '{endpoint}': {e}"))?
        .connect()
        .await
        .map_err(|e| format!("failed to connect to '{endpoint}': {e}"))
}

#[cfg(windows)]
struct PipeStream(tokio::net::windows::named_pipe::NamedPipeServer);

#[cfg(windows)]
impl tonic::transport::server::Connected for PipeStream {
    type ConnectInfo = ();
    fn connect_info(&self) -> Self::ConnectInfo {}
}

#[cfg(windows)]
impl tokio::io::AsyncRead for PipeStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

#[cfg(windows)]
impl tokio::io::AsyncWrite for PipeStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Start a gRPC server for `engine` on a local Named Pipe (Windows) or Unix Domain Socket (Unix).
pub async fn serve_engine_pipe(
    engine: Arc<Engine>,
    endpoint: &str,
) -> Result<(String, JoinHandle<()>), String> {
    let normalized = normalize_pipe_endpoint(endpoint);
    let svc = MeshService {
        engine: Arc::clone(&engine),
    };
    let engine_id = engine.id.clone();

    #[cfg(windows)]
    {
        let os_path = pipe_os_path(&normalized);
        let first_server = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&os_path)
            .map_err(|e| format!("failed to create named pipe '{os_path}': {e}"))?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<PipeStream, std::io::Error>>(32);
        let accept_path = os_path.clone();
        let mut accept_shutdown = engine.subscribe_shutdown();
        tokio::spawn(async move {
            let mut server = first_server;
            loop {
                tokio::select! {
                    _ = wait_shutdown_rx(&mut accept_shutdown) => break,
                    res = server.connect() => {
                        if res.is_err() {
                            break;
                        }
                    }
                }
                let next = tokio::net::windows::named_pipe::ServerOptions::new().create(&accept_path);
                if tx.send(Ok(PipeStream(server))).await.is_err() {
                    break;
                }
                match next {
                    Ok(s) => server = s,
                    Err(_) => break,
                }
            }
        });

        register_local_endpoint(&engine_id, &normalized);
        let _ = crate::auth::write_token_file(&engine_id, engine.admin_token());
        let incoming = tokio_stream::wrappers::ReceiverStream::new(rx);
        let mut srv_shutdown = engine.subscribe_shutdown();
        let handle = tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(MutonseMeshServer::new(svc.clone()))
                .add_service(MutonPluginServer::new(svc))
                .serve_with_incoming_shutdown(incoming, wait_shutdown_rx(&mut srv_shutdown))
                .await;
            unregister_local_endpoint(&engine_id);
            crate::auth::remove_token_file(&engine_id);
        });
        Ok((normalized, handle))
    }

    #[cfg(unix)]
    {
        let os_path = pipe_os_path(&normalized);
        let _ = fs::remove_file(&os_path);
        let listener = tokio::net::UnixListener::bind(&os_path)
            .map_err(|e| format!("failed to bind unix socket '{}': {e}", os_path.display()))?;
        let incoming = tokio_stream::wrappers::UnixListenerStream::new(listener);
        register_local_endpoint(&engine_id, &normalized);
        let _ = crate::auth::write_token_file(&engine_id, engine.admin_token());
        let cleanup_path = os_path.clone();
        let mut srv_shutdown = engine.subscribe_shutdown();
        let handle = tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(MutonseMeshServer::new(svc.clone()))
                .add_service(MutonPluginServer::new(svc))
                .serve_with_incoming_shutdown(incoming, wait_shutdown_rx(&mut srv_shutdown))
                .await;
            let _ = fs::remove_file(&cleanup_path);
            unregister_local_endpoint(&engine_id);
            crate::auth::remove_token_file(&engine_id);
        });
        Ok((normalized, handle))
    }
}

/// Start a `MutonPlugin` gRPC server on a local Named Pipe (Windows) or Unix Domain Socket (Unix).
pub async fn serve_plugin_pipe<S>(
    service: S,
    endpoint: &str,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<(String, JoinHandle<()>), String>
where
    S: MutonPlugin + Send + Sync + 'static,
{
    let normalized = normalize_pipe_endpoint(endpoint);

    #[cfg(windows)]
    {
        let os_path = pipe_os_path(&normalized);
        let first_server = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&os_path)
            .map_err(|e| format!("failed to create named pipe '{os_path}': {e}"))?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<PipeStream, std::io::Error>>(32);
        let accept_path = os_path.clone();
        let mut accept_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let mut server = first_server;
            loop {
                tokio::select! {
                    _ = wait_shutdown_rx(&mut accept_shutdown) => break,
                    res = server.connect() => {
                        if res.is_err() {
                            break;
                        }
                    }
                }
                let next =
                    tokio::net::windows::named_pipe::ServerOptions::new().create(&accept_path);
                if tx.send(Ok(PipeStream(server))).await.is_err() {
                    break;
                }
                match next {
                    Ok(s) => server = s,
                    Err(_) => break,
                }
            }
        });

        let incoming = tokio_stream::wrappers::ReceiverStream::new(rx);
        let handle = tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(MutonPluginServer::new(service))
                .serve_with_incoming_shutdown(incoming, wait_shutdown_rx(&mut shutdown))
                .await;
        });
        Ok((normalized, handle))
    }

    #[cfg(unix)]
    {
        let os_path = pipe_os_path(&normalized);
        let _ = fs::remove_file(&os_path);
        let listener = tokio::net::UnixListener::bind(&os_path)
            .map_err(|e| format!("failed to bind unix socket '{}': {e}", os_path.display()))?;
        let incoming = tokio_stream::wrappers::UnixListenerStream::new(listener);
        let cleanup_path = os_path.clone();
        let handle = tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(MutonPluginServer::new(service))
                .serve_with_incoming_shutdown(incoming, wait_shutdown_rx(&mut shutdown))
                .await;
            let _ = fs::remove_file(&cleanup_path);
        });
        Ok((normalized, handle))
    }
}

/// Start a `MutonPlugin` gRPC server on either a Pipe endpoint (`pipe://...`, `\\.\pipe\...`, `unix://...`)
/// or a TCP socket address (`host:port`).
pub async fn serve_plugin_endpoint<S>(
    service: S,
    listen: &str,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<(String, JoinHandle<()>), String>
where
    S: MutonPlugin + Send + Sync + 'static,
{
    if is_pipe_endpoint(listen) {
        serve_plugin_pipe(service, listen, shutdown).await
    } else {
        let addr: SocketAddr = listen
            .parse()
            .map_err(|e| format!("invalid listen address '{listen}': {e}"))?;
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| format!("failed to bind gRPC listener on {addr}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("failed to query local_addr: {e}"))?;
        let incoming = TcpListenerStream::new(listener);
        let handle = tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(MutonPluginServer::new(service))
                .serve_with_incoming_shutdown(incoming, wait_shutdown_rx(&mut shutdown))
                .await;
        });
        Ok((format!("http://{local_addr}"), handle))
    }
}

/// Start a gRPC server for `engine` on either a Pipe endpoint (`pipe://...`, `\\.\pipe\...`, `unix://...`)
/// or a TCP socket address (`host:port`).
pub async fn serve_engine_endpoint(
    engine: Arc<Engine>,
    listen: &str,
) -> Result<(String, JoinHandle<()>), String> {
    if is_pipe_endpoint(listen) {
        serve_engine_pipe(engine, listen).await
    } else {
        let addr: SocketAddr = listen
            .parse()
            .map_err(|e| format!("invalid listen address '{listen}': {e}"))?;
        let (bound, handle) = serve_engine(engine, addr).await?;
        Ok((format!("http://{bound}"), handle))
    }
}

/// Start a gRPC server for `engine` bound to `addr` (use port `0` for an ephemeral port).
pub async fn serve_engine(
    engine: Arc<Engine>,
    addr: SocketAddr,
) -> Result<(SocketAddr, JoinHandle<()>), String> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("failed to bind gRPC listener on {addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to query local_addr: {e}"))?;
    register_local_endpoint(&engine.id, &format!("http://{local_addr}"));
    let _ = crate::auth::write_token_file(&engine.id, engine.admin_token());
    let incoming = TcpListenerStream::new(listener);
    let engine_id_cleanup = engine.id.clone();
    let mut srv_shutdown = engine.subscribe_shutdown();
    let service = MeshService { engine };

    let handle = tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(MutonseMeshServer::new(service.clone()))
            .add_service(MutonPluginServer::new(service))
            .serve_with_incoming_shutdown(incoming, wait_shutdown_rx(&mut srv_shutdown))
            .await;
        unregister_local_endpoint(&engine_id_cleanup);
        crate::auth::remove_token_file(&engine_id_cleanup);
    });

    Ok((local_addr, handle))
}

/// Connect `engine` to a remote `mutonse` endpoint (`http://...` or `mutonse.<engine_id>`),
/// mount its `public` objects under `mutonse.<remote_engine_id>.*`, and subscribe to mesh updates.
pub async fn connect_peer(engine: Arc<Engine>, target: String) -> Result<PeerInfo, String> {
    let endpoint = resolve_endpoint(&target)?;
    let mut client = MutonseMeshClient::connect(endpoint.clone())
        .await
        .map_err(|e| format!("failed to connect to mutonse at '{endpoint}': {e}"))?;

    let hs = client
        .handshake(request(pb::HandshakeRequest {
            client_engine_id: engine.id.clone(),
        }))
        .await
        .map_err(|e| format!("handshake failed: {e}"))?
        .into_inner();

    let remote_id = hs.engine_id;
    // Import all services known by the remote engine into our distributed Service Mesh catalog
    for svc in hs.services {
        engine.learn_remote_service(ServiceInfo {
            service_name: svc.service_name,
            endpoint: svc.endpoint,
            owner_engine_id: svc.owner_engine_id,
            unregister: svc.unregister,
        });
    }

    let snap = client
        .get_public_objects(request(pb::GetPublicRequest {
            namespace_prefix: String::new(),
        }))
        .await
        .map_err(|e| format!("get_public_objects failed: {e}"))?
        .into_inner();

    let mut mounted = BTreeMap::new();
    let mut shared_entries = BTreeMap::new();
    for entry in snap.entries {
        if let Some(v) = entry.value {
            let v = proto_to_value(&v).map_err(|e| format!("'{}': {e}", entry.path))?;
            if entry.is_shared {
                shared_entries.insert(entry.path, v);
            } else {
                let remote_prefix = format!("mutonse.{remote_id}.");
                let mounted_path = if entry.path.starts_with(&remote_prefix) {
                    entry.path.clone()
                } else {
                    format!("{remote_prefix}{}", entry.path)
                };
                mounted.insert(mounted_path, v);
            }
        }
    }
    engine.mount_peer_objects(&remote_id, &endpoint, mounted);
    if !shared_entries.is_empty() {
        engine.join_shared_objects(&remote_id, shared_entries);
    }

    // Subscribe to live mesh updates (both objects and newly announced services) from the remote peer
    let mut stream = client
        .join_mesh(request(pb::JoinMeshRequest {
            client_engine_id: engine.id.clone(),
            namespace_prefix: String::new(),
        }))
        .await
        .map_err(|e| format!("join_mesh failed: {e}"))?
        .into_inner();

    let engine_bg = Arc::clone(&engine);
    let remote_id_bg = remote_id.clone();
    tokio::spawn(async move {
        while let Ok(Some(event)) = stream.message().await {
            if let Some(svc) = event.service {
                engine_bg.learn_remote_service(ServiceInfo {
                    service_name: svc.service_name,
                    endpoint: svc.endpoint,
                    owner_engine_id: svc.owner_engine_id,
                    unregister: svc.unregister,
                });
            }
            if event.is_delete || event.freeze_op != 0 || event.value.is_some() {
                let is_shared = event.is_shared || engine_bg.is_shared(&event.path);
                let target_path = if is_shared {
                    event.path
                } else {
                    let remote_prefix_bg = format!("mutonse.{remote_id_bg}.");
                    if event.path.starts_with(&remote_prefix_bg) {
                        event.path.clone()
                    } else {
                        format!("{remote_prefix_bg}{}", event.path)
                    }
                };
                let value = match event.value.as_ref().map(proto_to_value).transpose() {
                    Ok(value) => value,
                    Err(e) => {
                        engine_bg.log_event(
                            crate::event_log::LogLevel::Warn,
                            "mesh",
                            format!("ignored an update of '{target_path}': {e}"),
                        );
                        continue;
                    }
                };
                engine_bg.apply_mesh_replica_event(
                    &event.origin_engine_id,
                    target_path,
                    value,
                    event.hlc,
                    is_shared,
                    event.is_delete,
                    event.freeze_op,
                );
            }
        }
        // Stream ended -> automatically clean up disconnected peer state
        engine_bg.on_peer_disconnected(&remote_id_bg);
    });

    Ok(PeerInfo {
        engine_id: remote_id,
        endpoint,
    })
}

/// Push a single object modification or deletion to a remote peer via gRPC `PutObject`.
pub async fn push_remote_put(
    endpoint: String,
    sender_engine_id: String,
    remote_path: String,
    value: Option<Value>,
    hlc: u64,
    expected_etag: u64,
    is_delete: bool,
    freeze_op: u32,
) -> Result<(), String> {
    let channel = connect_channel(&endpoint)
        .await
        .map_err(|e| format!("failed to connect to peer '{endpoint}': {e}"))?;
    if value.as_ref().is_some_and(Value::has_bytes) {
        check_peer_reads_bytes(channel.clone(), &sender_engine_id).await?;
    }
    let mut client = MutonseMeshClient::new(channel);

    let resp = client
        .put_object(pb::PutObjectRequest {
            sender_engine_id,
            path: remote_path,
            value: value.as_ref().map(value_to_proto),
            hlc,
            expected_etag,
            is_delete,
            freeze_op,
        })
        .await
        .map_err(|e| format!("put_object RPC failed: {e}"))?
        .into_inner();

    if resp.ok {
        Ok(())
    } else {
        Err(resp.error)
    }
}

/// How a `CallMessage` RPC decides that the peer is gone (ADR-023 2.3).
#[derive(Clone, Copy)]
struct Liveness {
    /// Pause between two checks while a call is waiting for its response.
    interval: std::time::Duration,
    /// Longest wait for the answer to one check, and for establishing the connection.
    grace: std::time::Duration,
}

const LIVENESS: Liveness = Liveness {
    interval: std::time::Duration::from_secs(10),
    grace: std::time::Duration::from_secs(20),
};

/// Optional upper limit of one `CallMessage` RPC, including connecting: `MUTON_CALL_TIMEOUT_MS`.
/// Unset or `0` means no limit.
fn call_timeout_ms() -> Result<u64, crate::executor::RuntimeError> {
    match std::env::var("MUTON_CALL_TIMEOUT_MS") {
        Err(std::env::VarError::NotPresent) => Ok(0),
        other => other.ok().and_then(|v| v.trim().parse().ok()).ok_or_else(|| {
            crate::executor::RuntimeError::with_code(
                "type.mismatch",
                "MUTON_CALL_TIMEOUT_MS must be an integer >= 0 (milliseconds, 0 = no limit)",
            )
        }),
    }
}

/// Checks the peer until it stops answering; never returns while it is alive.
///
/// Calls the standard `grpc.health.v1.Health/Check`. Any answer proves the peer alive, including
/// `UNIMPLEMENTED` from the plugins that do not provide the service. HTTP/2 keepalive PINGs are not
/// used because gRPC servers close the connection ("too many pings") when a client sends them more
/// often than every 5 minutes during a call, unless each server is configured to allow it.
async fn wait_until_unresponsive(channel: tonic::transport::Channel, liveness: Liveness) {
    let mut client = tonic::client::Grpc::new(channel);
    loop {
        tokio::time::sleep(liveness.interval).await;
        let check = async {
            client.ready().await.ok()?;
            // `HealthCheckRequest { service: "" }` encodes to an empty message.
            let answer: Result<tonic::Response<()>, tonic::Status> = client
                .unary(
                    tonic::Request::new(()),
                    tonic::codegen::http::uri::PathAndQuery::from_static("/grpc.health.v1.Health/Check"),
                    tonic::codec::ProstCodec::default(),
                )
                .await;
            match answer {
                Err(status) if is_transport_failure(&status) => None,
                _ => Some(()),
            }
        };
        if !matches!(tokio::time::timeout(liveness.grace, check).await, Ok(Some(()))) {
            return;
        }
    }
}

/// Whether tonic built `status` from a transport error, rather than receiving it from the peer.
fn is_transport_failure(status: &tonic::Status) -> bool {
    std::error::Error::source(status).is_some()
}

/// Maps a failed RPC (the connection was already established) to an ADR-023 error code.
///
/// A status sent by the peer carries no `source()`; tonic sets one only when it built the status
/// itself from a transport error. A connection that breaks mid-call surfaces as `Unknown`,
/// `Internal` or `Cancelled` with a source, so the code alone cannot tell it from a peer's reply.
fn classify_grpc_status(status: &tonic::Status, endpoint: &str) -> crate::executor::RuntimeError {
    let transport_failure = is_transport_failure(status);
    match status.code() {
        tonic::Code::DeadlineExceeded => crate::http_client::unknown_outcome_error(
            "net.timeout",
            format!("gRPC call to '{endpoint}' timed out: {}", status.message()),
        ),
        tonic::Code::Cancelled if !transport_failure => crate::http_client::unknown_outcome_error(
            "net.cancelled",
            format!("gRPC call to '{endpoint}' was cancelled: {}", status.message()),
        ),
        code if transport_failure || code == tonic::Code::Unavailable => {
            crate::http_client::unknown_outcome_error(
                "net.response_lost",
                format!(
                    "gRPC connection lost during call to '{endpoint}': {}",
                    status.message()
                ),
            )
        }
        _ => crate::executor::RuntimeError::retryable(
            "remote.error",
            format!("gRPC call to '{endpoint}' failed ({:?}): {}", status.code(), status.message()),
        ),
    }
}

/// Runs `fut` until `deadline` (`None` = forever); returns `None` when the deadline expires.
async fn with_deadline<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    match deadline {
        Some(at) => tokio::time::timeout_at(at, fut).await.ok(),
        None => Some(fut.await),
    }
}

/// Invoke `CallMessage` RPC via the minimal `MutonPlugin` interface
/// (with automatic fallback to `MutonseMesh` for legacy endpoints).
///
/// Waits as long as the peer stays alive. Failing to connect in time is `net.connect_timeout`
/// (never sent); once sent, a peer that stops answering is `net.response_lost` and exceeding the
/// optional `MUTON_CALL_TIMEOUT_MS` or `muton.net:within` limit is `net.timeout` (both: outcome unknown).
pub async fn call_remote_message(
    endpoint: String,
    sender_engine_id: String,
    target_path: String,
    selector: String,
    args: Vec<Value>,
) -> Result<Value, crate::executor::RuntimeError> {
    let own_limit = match call_timeout_ms()? {
        0 => None,
        ms => std::time::Instant::now().checked_add(std::time::Duration::from_millis(ms)),
    };
    let deadline = crate::net_limit::earliest(own_limit, crate::net_limit::current());
    call_with_limits(endpoint, sender_engine_id, target_path, selector, args, deadline, LIVENESS)
        .await
}

async fn call_with_limits(
    endpoint: String,
    sender_engine_id: String,
    target_path: String,
    selector: String,
    args: Vec<Value>,
    deadline: Option<std::time::Instant>,
    liveness: Liveness,
) -> Result<Value, crate::executor::RuntimeError> {
    let req = pb::CallMessageRequest {
        sender_engine_id,
        target_path,
        selector,
        args: args.iter().map(|a| value_to_proto(&a.to_visible())).collect(),
    };

    let started = tokio::time::Instant::now();
    let deadline = deadline.map(tokio::time::Instant::from_std);
    let connect_by = started + liveness.grace;
    let connect_by = deadline.map_or(connect_by, |d| d.min(connect_by));

    let channel = tokio::time::timeout_at(connect_by, connect_channel(&endpoint))
        .await
        .map_err(|_| {
            crate::executor::RuntimeError::retryable(
                "net.connect_timeout",
                format!("connecting to gRPC plugin/peer '{endpoint}' timed out after {} ms", started.elapsed().as_millis()),
            )
        })?
        .map_err(|e| {
            crate::executor::RuntimeError::retryable(
                "net.unreachable",
                format!("failed to connect to gRPC plugin/peer '{endpoint}': {e}"),
            )
        })?;
    let mut plugin_client = MutonPluginClient::new(channel.clone());

    if args.iter().any(Value::has_bytes) {
        let check = check_peer_reads_bytes(channel.clone(), &req.sender_engine_id);
        // Nothing has been sent yet, so running out of time here is a failure to connect.
        tokio::time::timeout_at(connect_by, check)
            .await
            .unwrap_or_else(|_| Err("the handshake timed out".to_string()))
            .map_err(|e| {
                crate::executor::RuntimeError::with_code(
                    "remote.error",
                    format!("cannot send byte[] to '{endpoint}': {e}"),
                )
            })?;
    }

    let alive_channel = channel.clone();
    let rpc = async {
        match plugin_client.call_message(request(req.clone())).await {
            Err(status) if status.code() == tonic::Code::Unimplemented => {
                MutonseMeshClient::new(channel).call_message(request(req)).await
            }
            other => other,
        }
    };
    let rpc_while_alive = async {
        tokio::select! {
            biased;
            result = rpc => result.map_err(|e| classify_grpc_status(&e, &endpoint)),
            () = wait_until_unresponsive(alive_channel, liveness) => {
                Err(crate::http_client::unknown_outcome_error(
                    "net.response_lost",
                    format!("gRPC peer '{endpoint}' stopped responding during the call"),
                ))
            }
        }
    };
    let resp = with_deadline(deadline, rpc_while_alive)
        .await
        .ok_or_else(|| {
            crate::http_client::unknown_outcome_error(
                "net.timeout",
                format!(
                    "gRPC call to '{endpoint}' got no response within {} ms",
                    started.elapsed().as_millis()
                ),
            )
        })??
        .into_inner();

    if resp.ok {
        resp.result
            .as_ref()
            .map_or(Ok(Value::Void), proto_to_value)
            .map_err(|e| crate::executor::RuntimeError::with_code("remote.error", e))
    } else {
        Err(crate::executor::RuntimeError::retryable(
            "remote.error",
            resp.error,
        ))
    }
}

/// Synchronous wrapper for `call_remote_message` usable from block worker threads.
pub fn call_remote_message_blocking(
    endpoint: String,
    sender_engine_id: String,
    target_path: String,
    selector: String,
    args: Vec<Value>,
) -> Result<Value, crate::executor::RuntimeError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            crate::executor::RuntimeError::with_code(
                "runtime.error",
                format!("failed to create gRPC client runtime: {e}"),
            )
        })?;
    rt.block_on(call_remote_message(
        endpoint,
        sender_engine_id,
        target_path,
        selector,
        args,
    ))
}

/// Push a service announcement to a connected peer via `AnnounceService`.
pub async fn push_service_announcement(endpoint: String, info: ServiceInfo) -> Result<(), String> {
    let channel = connect_channel(&endpoint).await?;
    let mut client = MutonseMeshClient::new(channel);
    let resp = client
        .announce_service(pb::ServiceEntry {
            service_name: info.service_name,
            endpoint: info.endpoint,
            owner_engine_id: info.owner_engine_id,
            unregister: info.unregister,
        })
        .await
        .map_err(|e| format!("announce_service RPC failed: {e}"))?
        .into_inner();
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error)
    }
}

/// Notify a connected peer that `leaving_engine_id` is gracefully shutting down and
/// relinquishing ownership of its mounted objects and services.
pub async fn push_peer_leave(endpoint: String, leaving_engine_id: String) -> Result<(), String> {
    let channel = connect_channel(&endpoint).await?;
    let mut client = MutonseMeshClient::new(channel);
    let resp = client
        .leave_peer(pb::LeavePeerRequest { leaving_engine_id })
        .await
        .map_err(|e| format!("leave_peer RPC failed: {e}"))?
        .into_inner();
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error)
    }
}

async fn wait_shutdown_rx(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

pub fn new_mesh_channel() -> broadcast::Sender<MeshUpdate> {
    let (tx, _rx) = broadcast::channel(256);
    tx
}

/// Result returned when executing a muton script on a remote `muton_se` via gRPC.
#[derive(Debug, Clone)]
pub struct RemoteExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub anonymous_result: Option<(String, Value)>,
    /// Code of `muton.process:exit`, 0 if the script ended normally.
    pub exit_code: i32,
}

/// Adds the admin bearer token, if there is one, to a request.
pub fn attach_admin_token<T>(
    mut req: tonic::Request<T>,
    token: Option<&str>,
) -> Result<tonic::Request<T>, String> {
    if let Some(tok) = token {
        let val: tonic::metadata::MetadataValue<_> = format!("Bearer {tok}")
            .parse()
            .map_err(|e| format!("invalid admin token header: {e}"))?;
        req.metadata_mut().insert("authorization", val);
    }
    Ok(req)
}

/// gRPC client used by `muton_cli` to attach to a running `muton_se` server
/// (local or over the network).
#[derive(Clone)]
pub struct RemoteClient {
    pub endpoint: String,
    pub engine_id: String,
    pub version: String,
    token: Option<String>,
    client: MutonseMeshClient<tonic::transport::Channel>,
}

impl RemoteClient {
    /// Connect to a running `muton_se` by engine ID (`<id>` / `mutonse.<id>`),
    /// pipe endpoint (`pipe://...` / `\\.\pipe\...`), or TCP URL (`http://host:port`),
    /// automatically loading the local per-user admin token if present.
    pub async fn connect(target: &str) -> Result<Self, String> {
        Self::connect_with_token(target, None).await
    }

    /// Connect to a running `muton_se` with an optional explicit admin bearer token.
    pub async fn connect_with_token(
        target: &str,
        explicit_token: Option<&str>,
    ) -> Result<Self, String> {
        let endpoint = resolve_endpoint(target)?;
        let channel = connect_channel(&endpoint).await?;
        let mut client = MutonseMeshClient::new(channel);
        let resp = client
            .handshake(pb::HandshakeRequest {
                client_engine_id: "muton_cli".to_string(),
            })
            .await
            .map_err(|e| format!("handshake with '{endpoint}' failed: {e}"))?
            .into_inner();
        let token = crate::auth::resolve_client_token(&resp.engine_id, explicit_token);
        Ok(Self {
            endpoint,
            engine_id: resp.engine_id,
            version: resp.version,
            token,
            client,
        })
    }

    /// Override or clear the bearer token sent on subsequent RPC calls (useful for tests).
    pub fn set_token(&mut self, token: Option<String>) {
        self.token = token;
    }

    fn attach_auth<T>(&self, req: tonic::Request<T>) -> Result<tonic::Request<T>, String> {
        attach_admin_token(req, self.token.as_deref())
    }

    /// Execute a muton script snippet on the attached `muton_se`.
    pub async fn exec_snippet(
        &mut self,
        source: &str,
        interactive: bool,
    ) -> Result<RemoteExecOutput, String> {
        self.send_snippet(source, interactive, false).await
    }

    /// Execute a script on the attached `muton_se` and have that engine reclaim the script's file
    /// boundary when it ends, whether it succeeds or fails (ADR-027).
    pub async fn exec_snippet_oneshot(&mut self, source: &str) -> Result<RemoteExecOutput, String> {
        self.send_snippet(source, false, true).await
    }

    async fn send_snippet(
        &mut self,
        source: &str,
        interactive: bool,
        oneshot: bool,
    ) -> Result<RemoteExecOutput, String> {
        let req = self.attach_auth(request(pb::ExecSnippetRequest {
            source: source.to_string(),
            interactive,
            oneshot,
        }))?;
        let resp = self
            .client
            .exec_snippet(req)
            .await
            .map_err(|e| format!("remote execution failed: {e}"))?
            .into_inner();
        if oneshot && !resp.oneshot {
            let result = if resp.ok {
                "the script finished".to_string()
            } else {
                resp.error
            };
            return Err(format!(
                "the attached engine does not support --oneshot, so the script's state remains there ({result})"
            ));
        }
        if !resp.ok {
            return Err(resp.error);
        }
        let anonymous_result = if !resp.anonymous_path.is_empty() {
            resp.anonymous_value
                .as_ref()
                .map(|v| proto_to_value(v).map(|v| (resp.anonymous_path.clone(), v)))
                .transpose()?
        } else {
            None
        };
        Ok(RemoteExecOutput {
            stdout: resp.stdout,
            stderr: resp.stderr,
            anonymous_result,
            exit_code: resp.exit_code as i32,
        })
    }

    /// Execute a `mutonse:<cmd>` administrative command on the attached `muton_se`.
    pub async fn exec_command(&mut self, command: &str) -> Result<String, String> {
        let req = self.attach_auth(tonic::Request::new(pb::ExecCommandRequest {
            command: command.to_string(),
        }))?;
        let resp = self
            .client
            .exec_command(req)
            .await
            .map_err(|e| format!("remote command failed: {e}"))?
            .into_inner();
        if resp.ok {
            Ok(resp.output)
        } else {
            Err(resp.error)
        }
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::*;

    #[test]
    fn versions_that_read_bytes() {
        for (version, reads) in [
            ("0.4.1", true), ("0.4.10", true), ("0.5.0", true), ("1.0.0", true), ("0.4.1-rc1", true),
            ("0.4.0", false), ("0.3.9", false), ("", false), ("unknown", false),
        ] {
            assert_eq!(version_reads_bytes(version), reads, "{version}");
        }
    }

    use pb::muton_plugin_server::{MutonPlugin, MutonPluginServer};
    use std::time::Duration;

    const FAST: Liveness = Liveness {
        interval: Duration::from_millis(100),
        grace: Duration::from_millis(400),
    };

    async fn call(
        addr: std::net::SocketAddr,
        limit: Option<Duration>,
    ) -> Result<Value, crate::executor::RuntimeError> {
        let s = String::new;
        let deadline = limit.map(|d| std::time::Instant::now() + d);
        call_with_limits(format!("http://{addr}"), s(), s(), s(), vec![], deadline, FAST).await
    }

    struct SlowPlugin;
    #[tonic::async_trait]
    impl MutonPlugin for SlowPlugin {
        async fn call_message(
            &self,
            _request: tonic::Request<pb::CallMessageRequest>,
        ) -> Result<tonic::Response<pb::CallMessageResponse>, tonic::Status> {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Ok(tonic::Response::new(pb::CallMessageResponse {
                ok: true,
                result: Some(value_to_proto(&Value::Int(7))),
                error: String::new(),
            }))
        }
    }

    // The plugin has no health service, so each check is answered with UNIMPLEMENTED.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_but_alive_peer_is_awaited_unless_a_limit_is_set() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(MutonPluginServer::new(SlowPlugin))
                .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
        );
        assert_eq!(call(addr, None).await.unwrap(), Value::Int(7));
        assert_eq!(call(addr, Some(Duration::from_millis(300))).await.unwrap_err().code, "net.timeout");
    }

    // The kernel completes the TCP handshake, but nobody reads the socket (like SIGSTOP).
    #[tokio::test]
    async fn frozen_peer_is_reported_without_any_limit() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let err = call(listener.local_addr().unwrap(), None).await.unwrap_err();
        assert_eq!(err.code, "net.response_lost");
        assert!(err.retryable);
    }
}

//! Model Context Protocol (MCP) Server plugin for `mutonse`.
//!
//! Speaks MCP JSON-RPC 2.0 (`2024-11-05`) over stdio and bridges AI agents to any
//! running `mutonse` instance via its gRPC interface (`mutonse.proto`).
//!
//! Usage:
//!   # Attach to an already running public `mutonse` node:
//!   muton-plugin-mcp --connect http://127.0.0.1:50051
//!   muton-plugin-mcp --connect mutonse.e_xxxx
//!
//! Running scripts needs the admin token of that node: `--token`, `MUTON_ADMIN_TOKEN` or the
//! token file of the same user on the same machine (read automatically).
//!
//!   # Or launch with an embedded standalone `mutonse` engine:
//!   muton-plugin-mcp

mod json;

use std::sync::Arc;

use json::Json;
use mutonse::mesh::{attach_admin_token, proto_to_value, request, value_to_proto};
use mutonse::pb::mutonse_mesh_client::MutonseMeshClient;
use mutonse::pb::{
    CallMessageRequest, GetPublicRequest, HandshakeRequest, PutObjectRequest,
};
use mutonse::value::Value;
use mutonse::Engine;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "muton-plugin-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct McpServer {
    endpoint: String,
    client_id: String,
    token: Option<String>,
}

impl McpServer {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            client_id: format!("mcp_{}", Engine::generate_id()),
            token: None,
        }
    }

    /// Use this admin token instead of looking one up.
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }

    async fn connect(&self) -> Result<MutonseMeshClient<tonic::transport::Channel>, String> {
        MutonseMeshClient::connect(self.endpoint.clone())
            .await
            .map_err(|e| format!("failed to connect to mutonse at '{}': {e}", self.endpoint))
    }

    /// Process a single JSON-RPC 2.0 line and return an optional response JSON line.
    pub async fn handle_line(&self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let req = match json::parse(trimmed) {
            Ok(v) => v,
            Err(err) => {
                return Some(json_rpc_error(Json::Null, -32700, &format!("Parse error: {err}")).to_json_string());
            }
        };

        let id = req.get("id").cloned();
        let method = match req.get("method").and_then(Json::as_str) {
            Some(m) => m,
            None => {
                return id.map(|id| json_rpc_error(id, -32600, "Invalid Request: missing method").to_json_string());
            }
        };
        let params = req.get("params");

        // Notifications have no `id` and expect no response.
        if id.is_none() {
            return None;
        }
        let id = id.unwrap();

        let resp = match method {
            "initialize" => json_rpc_ok(
                id,
                Json::obj([
                    ("protocolVersion", Json::s(MCP_PROTOCOL_VERSION)),
                    (
                        "capabilities",
                        Json::obj([
                            ("tools", Json::obj(Vec::<(&str, Json)>::new())),
                            ("resources", Json::obj(Vec::<(&str, Json)>::new())),
                        ]),
                    ),
                    (
                        "serverInfo",
                        Json::obj([
                            ("name", Json::s(SERVER_NAME)),
                            ("version", Json::s(SERVER_VERSION)),
                        ]),
                    ),
                ]),
            ),
            "ping" => json_rpc_ok(id, Json::obj(Vec::<(&str, Json)>::new())),
            "tools/list" => json_rpc_ok(id, Json::obj([("tools", tool_definitions())])),
            "tools/call" => self.handle_tool_call(id, params).await,
            "resources/list" => json_rpc_ok(id, Json::obj([("resources", resource_definitions())])),
            "resources/read" => self.handle_resource_read(id, params).await,
            other => json_rpc_error(id, -32601, &format!("Method not found: {other}")),
        };
        Some(resp.to_json_string())
    }

    async fn handle_tool_call(&self, id: Json, params: Option<&Json>) -> Json {
        let Some(name) = params.and_then(|p| p.get("name")).and_then(Json::as_str) else {
            return json_rpc_error(id, -32602, "Invalid params: missing tool 'name'");
        };
        let args = params.and_then(|p| p.get("arguments"));

        let result: Result<String, String> = match name {
            "muton_eval" => {
                let source = match args.and_then(|a| a.get("source")).and_then(Json::as_str) {
                    Some(s) => s,
                    None => return json_rpc_ok(id, tool_error("missing required string argument 'source'")),
                };
                self.call_muton_message("mutonse", "eval", vec![Value::str(source.to_string())])
                    .await
                    .map(|v| v.to_string())
            }
            "muton_call_message" => {
                let target = match args.and_then(|a| a.get("target")).and_then(Json::as_str) {
                    Some(s) => s,
                    None => return json_rpc_ok(id, tool_error("missing required string argument 'target'")),
                };
                let selector = match args.and_then(|a| a.get("selector")).and_then(Json::as_str) {
                    Some(s) => s,
                    None => return json_rpc_ok(id, tool_error("missing required string argument 'selector'")),
                };
                let call_args: Vec<Value> = args
                    .and_then(|a| a.get("args"))
                    .and_then(Json::as_array)
                    .map(|items| items.iter().map(json_to_value).collect())
                    .unwrap_or_default();
                self.call_muton_message(target, selector, call_args)
                    .await
                    .map(|v| v.to_string())
            }
            "muton_list_objects" => self.fetch_objects_json().await.map(|j| j.to_json_string()),
            "muton_get_object" => {
                let path = match args.and_then(|a| a.get("path")).and_then(Json::as_str) {
                    Some(s) => s,
                    None => return json_rpc_ok(id, tool_error("missing required string argument 'path'")),
                };
                self.rpc_get_object(path).await
            }
            "muton_put_object" => {
                let path = match args.and_then(|a| a.get("path")).and_then(Json::as_str) {
                    Some(s) => s,
                    None => return json_rpc_ok(id, tool_error("missing required string argument 'path'")),
                };
                let val = match args.and_then(|a| a.get("value")) {
                    Some(v) => json_to_value(v),
                    None => return json_rpc_ok(id, tool_error("missing required argument 'value'")),
                };
                self.rpc_put_object(path, val).await
            }
            "muton_undo" => self
                .call_muton_message("mutonse", "undo", vec![])
                .await
                .map(|v| format!("undo: {v}")),
            "muton_redo" => self
                .call_muton_message("mutonse", "redo", vec![])
                .await
                .map(|v| format!("redo: {v}")),
            "muton_commit" => self
                .call_muton_message("mutonse", "commit", vec![])
                .await
                .map(|_| "committed".to_string()),
            "muton_uml" => {
                let source = match args.and_then(|a| a.get("source")).and_then(Json::as_str) {
                    Some(s) => s,
                    None => return json_rpc_ok(id, tool_error("missing required string argument 'source'")),
                };
                let kind = args
                    .and_then(|a| a.get("kind"))
                    .and_then(Json::as_str)
                    .unwrap_or("object");
                self.call_muton_message(
                    "mutonse",
                    "uml",
                    vec![Value::str(source.to_string()), Value::str(kind.to_string())],
                )
                .await
                .map(|v| v.to_string())
            }
            "muton_list_services" => self.fetch_services_json().await.map(|j| j.to_json_string()),
            other => Err(format!("unknown tool '{other}'")),
        };

        match result {
            Ok(text) => json_rpc_ok(id, tool_ok(&text)),
            Err(err) => json_rpc_ok(id, tool_error(&err)),
        }
    }

    async fn handle_resource_read(&self, id: Json, params: Option<&Json>) -> Json {
        let Some(uri) = params.and_then(|p| p.get("uri")).and_then(Json::as_str) else {
            return json_rpc_error(id, -32602, "Invalid params: missing resource 'uri'");
        };
        let payload = match uri {
            "muton://objects" => self.fetch_objects_json().await,
            "muton://services" => self.fetch_services_json().await,
            other => Err(format!("unknown resource URI '{other}'")),
        };
        match payload {
            Ok(data) => json_rpc_ok(
                id,
                Json::obj([(
                    "contents",
                    Json::Array(vec![Json::obj([
                        ("uri", Json::s(uri)),
                        ("mimeType", Json::s("application/json")),
                        ("text", Json::s(data.to_json_string())),
                    ])]),
                )]),
            ),
            Err(err) => json_rpc_error(id, -32000, &err),
        }
    }

    async fn call_muton_message(
        &self,
        target: &str,
        selector: &str,
        args: Vec<Value>,
    ) -> Result<Value, String> {
        let mut client = self.connect().await?;
        // Asked every time, because the engine may have been restarted with another token.
        let engine_id = client
            .handshake(HandshakeRequest {
                client_engine_id: self.client_id.clone(),
            })
            .await
            .map_err(|e| format!("gRPC Handshake failed: {e}"))?
            .into_inner()
            .engine_id;
        let token = mutonse::auth::resolve_client_token(&engine_id, self.token.as_deref());
        let call = request(CallMessageRequest {
            sender_engine_id: self.client_id.clone(),
            target_path: target.to_string(),
            selector: selector.to_string(),
            args: args.iter().map(value_to_proto).collect(),
        });
        let resp = client
            .call_message(attach_admin_token(call, token.as_deref())?)
            .await
            .map_err(|e| format!("gRPC CallMessage failed: {e}"))?
            .into_inner();
        if !resp.ok {
            return Err(resp.error);
        }
        Ok(resp
            .result
            .as_ref()
            .map_or(Ok(Value::Void), proto_to_value)?)
    }

    async fn rpc_get_object(&self, path: &str) -> Result<String, String> {
        let mut client = self.connect().await?;
        let snap = client
            .get_public_objects(request(GetPublicRequest {
                namespace_prefix: path.to_string(),
            }))
            .await
            .map_err(|e| format!("gRPC GetPublicObjects failed: {e}"))?
            .into_inner();
        let entry = snap
            .entries
            .into_iter()
            .find(|e| e.path == path)
            .ok_or_else(|| format!("object '{path}' not found or not accessible"))?;
        let val = entry
            .value
            .as_ref()
            .map_or(Ok(Value::Void), proto_to_value)?;
        Ok(val.to_string())
    }

    async fn rpc_put_object(&self, path: &str, value: Value) -> Result<String, String> {
        let mut client = self.connect().await?;
        let resp = client
            .put_object(PutObjectRequest {
                sender_engine_id: self.client_id.clone(),
                path: path.to_string(),
                value: Some(value_to_proto(&value)),
                hlc: 0,
                expected_etag: 0,
                is_delete: false,
                freeze_op: 0,
            })
            .await
            .map_err(|e| format!("gRPC PutObject failed: {e}"))?
            .into_inner();
        if !resp.ok {
            return Err(resp.error);
        }
        Ok(format!("updated {path} = {value}"))
    }

    async fn fetch_objects_json(&self) -> Result<Json, String> {
        let mut client = self.connect().await?;
        let snap = client
            .get_public_objects(request(GetPublicRequest {
                namespace_prefix: String::new(),
            }))
            .await
            .map_err(|e| format!("gRPC GetPublicObjects failed: {e}"))?
            .into_inner();
        let entries = snap.entries.into_iter().map(|entry| {
            let val = entry
                .value
                .as_ref()
                .map_or(Ok(Value::Void), proto_to_value)?;
            Ok((entry.path, value_to_json(&val)))
        })
        .collect::<Result<Vec<_>, String>>()?;
        Ok(Json::obj([
            ("engine_id", Json::s(snap.engine_id)),
            ("objects", Json::obj(entries)),
        ]))
    }

    async fn fetch_services_json(&self) -> Result<Json, String> {
        let mut client = self.connect().await?;
        let hs = client
            .handshake(HandshakeRequest {
                client_engine_id: self.client_id.clone(),
            })
            .await
            .map_err(|e| format!("gRPC Handshake failed: {e}"))?
            .into_inner();
        let services: Vec<Json> = hs
            .services
            .into_iter()
            .map(|s| {
                Json::obj([
                    ("service_name", Json::s(s.service_name)),
                    ("endpoint", Json::s(s.endpoint)),
                    ("owner_engine_id", Json::s(s.owner_engine_id)),
                ])
            })
            .collect();
        Ok(Json::obj([
            ("engine_id", Json::s(hs.engine_id)),
            ("services", Json::Array(services)),
        ]))
    }
}

fn json_rpc_ok(id: Json, result: Json) -> Json {
    Json::obj([
        ("jsonrpc", Json::s("2.0")),
        ("id", id),
        ("result", result),
    ])
}

fn json_rpc_error(id: Json, code: i64, message: &str) -> Json {
    Json::obj([
        ("jsonrpc", Json::s("2.0")),
        ("id", id),
        (
            "error",
            Json::obj([("code", Json::Int(code)), ("message", Json::s(message))]),
        ),
    ])
}

fn tool_ok(text: &str) -> Json {
    Json::obj([
        (
            "content",
            Json::Array(vec![Json::obj([
                ("type", Json::s("text")),
                ("text", Json::s(text)),
            ])]),
        ),
        ("isError", Json::Bool(false)),
    ])
}

fn tool_error(message: &str) -> Json {
    Json::obj([
        (
            "content",
            Json::Array(vec![Json::obj([
                ("type", Json::s("text")),
                ("text", Json::s(message)),
            ])]),
        ),
        ("isError", Json::Bool(true)),
    ])
}

fn value_to_json(v: &Value) -> Json {
    match v {
        Value::Void => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(n) => Json::Int(*n),
        Value::Float(f) => Json::Float(*f),
        Value::String(s) => Json::String(s.to_string()),
        Value::Array(items) => Json::Array(items.iter().map(value_to_json).collect()),
        Value::Byte(b) => Json::Int(i64::from(*b)),
        Value::Bytes(items) => Json::Array(items.iter().map(|b| Json::Int(i64::from(*b))).collect()),
    }
}

fn json_to_value(j: &Json) -> Value {
    match j {
        Json::Null => Value::Void,
        Json::Bool(b) => Value::Bool(*b),
        Json::Int(n) => Value::Int(*n),
        Json::Float(f) => Value::Float(*f),
        Json::String(s) => Value::str(s.clone()),
        Json::Array(items) => Value::array(items.iter().map(json_to_value).collect()),
        Json::Object(_) => Value::str(j.to_json_string()),
    }
}

fn tool_def(name: &str, description: &str, props: Vec<(&str, &str, &str)>, required: Vec<&str>) -> Json {
    let prop_entries = props.into_iter().map(|(k, ty, desc)| {
        (
            k,
            Json::obj([("type", Json::s(ty)), ("description", Json::s(desc))]),
        )
    });
    Json::obj([
        ("name", Json::s(name)),
        ("description", Json::s(description)),
        (
            "inputSchema",
            Json::obj([
                ("type", Json::s("object")),
                ("properties", Json::obj(prop_entries)),
                (
                    "required",
                    Json::Array(required.into_iter().map(Json::s).collect()),
                ),
            ]),
        ),
    ])
}

fn tool_definitions() -> Json {
    Json::Array(vec![
        tool_def(
            "muton_eval",
            "Execute a muton script snippet inside the connected mutonse engine",
            vec![("source", "string", "muton script source code to execute")],
            vec!["source"],
        ),
        tool_def(
            "muton_call_message",
            "Invoke a muton message (`<target>:<selector>(args...)`), including func, Wasm, and gRPC Service Mesh plugins",
            vec![
                ("target", "string", "Target object/namespace path (e.g. 'SampleA', 'ext.curl', 'mutonse')"),
                ("selector", "string", "Message/func selector name"),
                ("args", "array", "Optional list of arguments"),
            ],
            vec!["target", "selector"],
        ),
        tool_def(
            "muton_list_objects",
            "List public objects currently visible in the mutonse Object Graph",
            vec![],
            vec![],
        ),
        tool_def(
            "muton_get_object",
            "Read a single public object value by fully-qualified path",
            vec![("path", "string", "Fully-qualified object path (e.g. 'App.count')")],
            vec!["path"],
        ),
        tool_def(
            "muton_put_object",
            "Write a value to a writable public/protected object path",
            vec![
                ("path", "string", "Fully-qualified object path"),
                ("value", "string", "New value (string, number, boolean, or array)"),
            ],
            vec!["path", "value"],
        ),
        tool_def(
            "muton_undo",
            "Undo the last version in the mutonse Object Graph",
            vec![],
            vec![],
        ),
        tool_def(
            "muton_redo",
            "Redo one undone version in the mutonse Object Graph",
            vec![],
            vec![],
        ),
        tool_def(
            "muton_commit",
            "Commit current Object Graph state and discard Undo buffers",
            vec![],
            vec![],
        ),
        tool_def(
            "muton_uml",
            "Generate a Mermaid UML diagram (object, sequence, or dag) from muton source",
            vec![
                ("source", "string", "muton script source code"),
                ("kind", "string", "Diagram kind: 'object' (default), 'sequence', or 'dag'"),
            ],
            vec!["source"],
        ),
        tool_def(
            "muton_list_services",
            "List services registered in the connected mutonse gRPC Service Mesh",
            vec![],
            vec![],
        ),
    ])
}

fn resource_definitions() -> Json {
    Json::Array(vec![
        Json::obj([
            ("uri", Json::s("muton://objects")),
            ("name", Json::s("mutonse Object Graph")),
            ("description", Json::s("Current snapshot of public objects in mutonse")),
            ("mimeType", Json::s("application/json")),
        ]),
        Json::obj([
            ("uri", Json::s("muton://services")),
            ("name", Json::s("mutonse Service Mesh Catalog")),
            ("description", Json::s("gRPC services available across the mutonse Service Mesh")),
            ("mimeType", Json::s("application/json")),
        ]),
    ])
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut connect_target: Option<String> = None;
    let mut token: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--connect" => {
                i += 1;
                connect_target = args.get(i).cloned();
            }
            "--token" => {
                i += 1;
                token = args.get(i).cloned();
            }
            "--help" | "-h" => {
                eprintln!("Usage: muton-plugin-mcp [--connect <http://host:port | mutonse.id>] [--token <admin token>]");
                return;
            }
            _ => {}
        }
        i += 1;
    }

    // Keep embedded engine handle alive if started in standalone mode.
    let mut _embedded_srv = None;
    let endpoint = match connect_target {
        Some(target) => match mutonse::mesh::resolve_endpoint(&target) {
            Ok(ep) => ep,
            Err(err) => {
                eprintln!("muton-plugin-mcp: {err}");
                std::process::exit(1);
            }
        },
        None => {
            let engine = Arc::new(Engine::spawn());
            token = Some(engine.admin_token().to_string());
            match engine.serve_grpc("127.0.0.1:0".parse().unwrap()).await {
                Ok((addr, srv)) => {
                    _embedded_srv = Some(srv);
                    format!("http://{addr}")
                }
                Err(err) => {
                    eprintln!("muton-plugin-mcp: failed to start embedded mutonse: {err}");
                    std::process::exit(1);
                }
            }
        }
    };

    let server = McpServer::new(endpoint).with_token(token);
    let stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut lines = stdin.lines();

    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(reply) = server.handle_line(&line).await {
            if stdout.write_all(reply.as_bytes()).await.is_err() {
                break;
            }
            if stdout.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_server_end_to_end_tools_and_resources_over_grpc() {
        let engine = Arc::new(Engine::spawn());
        engine.register_mesh_service("ext.demo", "http://127.0.0.1:59999");
        let (addr, _srv) = engine
            .serve_grpc("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        let mcp = McpServer::new(format!("http://{addr}"));

        // 1. initialize
        let init_resp = mcp
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .await
            .unwrap();
        let init_json = json::parse(&init_resp).unwrap();
        assert_eq!(
            init_json.get("result").and_then(|r| r.get("protocolVersion")).and_then(Json::as_str),
            Some(MCP_PROTOCOL_VERSION)
        );

        // Notification returns None
        assert!(mcp
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none());

        // 2. tools/list
        let list_resp = mcp
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap();
        let list_json = json::parse(&list_resp).unwrap();
        let tools = list_json
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Json::as_array)
            .unwrap();
        assert!(tools.len() >= 10);

        // 3. tools/call -> muton_eval (creates a public object)
        let eval_resp = mcp
            .handle_line(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"muton_eval","arguments":{"source":"public Counter { var n = 10; } stdout << Counter.n;"}}}"#,
            )
            .await
            .unwrap();
        let eval_json = json::parse(&eval_resp).unwrap();
        assert_eq!(
            eval_json.get("result").and_then(|r| r.get("isError")),
            Some(&Json::Bool(false))
        );
        let eval_text = eval_json
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(Json::as_array)
            .unwrap()[0]
            .get("text")
            .and_then(Json::as_str)
            .unwrap();
        assert_eq!(eval_text, "10");

        // 4. tools/call -> muton_put_object & muton_get_object
        let counter_path = format!("mutonse.{}.Counter.n", engine.id);
        let _ = mcp
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"muton_put_object","arguments":{{"path":"{counter_path}","value":42}}}}}}"#
            ))
            .await
            .unwrap();
        let get_resp = mcp
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"muton_get_object","arguments":{{"path":"{counter_path}"}}}}}}"#
            ))
            .await
            .unwrap();
        assert!(get_resp.contains("\"text\":\"42\""));

        // 5. tools/call -> muton_undo rolls Counter.n back to 10!
        let _ = mcp
            .handle_line(
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"muton_undo","arguments":{}}}"#,
            )
            .await
            .unwrap();
        let get_after_undo = mcp
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"muton_get_object","arguments":{{"path":"{counter_path}"}}}}}}"#
            ))
            .await
            .unwrap();
        assert!(get_after_undo.contains("\"text\":\"10\""));

        // 6. tools/call -> muton_uml
        let uml_resp = mcp
            .handle_line(
                r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"muton_uml","arguments":{"source":"App { var x = 1; }","kind":"object"}}}"#,
            )
            .await
            .unwrap();
        assert!(uml_resp.contains("classDiagram"));

        // 7. resources/read -> muton://services
        let svc_resp = mcp
            .handle_line(
                r#"{"jsonrpc":"2.0","id":9,"method":"resources/read","params":{"uri":"muton://services"}}"#,
            )
            .await
            .unwrap();
        assert!(svc_resp.contains("ext.demo"));
    }
}

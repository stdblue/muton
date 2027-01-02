use std::env;
use std::net::SocketAddr;
use std::process::Command;

use mutonse::mesh::{proto_to_value, value_to_proto};
use mutonse::pb;
use mutonse::pb::muton_plugin_server::{MutonPlugin, MutonPluginServer};
use mutonse::value::Value;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

struct CurlPluginService;

#[tonic::async_trait]
impl MutonPlugin for CurlPluginService {
    async fn call_message(
        &self,
        request: Request<pb::CallMessageRequest>,
    ) -> Result<Response<pb::CallMessageResponse>, Status> {
        let req = request.into_inner();
        let args: Vec<Value> = req.args.iter().map(proto_to_value).collect::<Result<_, _>>().map_err(Status::invalid_argument)?;

        // `curl` blocks until it finishes; keep the async workers free to answer liveness checks.
        let result = tokio::task::spawn_blocking(move || match req.selector.as_str() {
            "get" => handle_get(&args),
            "post" => handle_post(&args),
            "status" => handle_status(&args),
            other => Err(format!(
                "muton-plugin-curl: unknown selector ':{other}' (supported: :get, :post, :status)"
            )),
        })
        .await
        .map_err(|e| Status::internal(format!("curl task failed: {e}")))?;

        match result {
            Ok(val) => Ok(Response::new(pb::CallMessageResponse {
                ok: true,
                result: Some(value_to_proto(&val)),
                error: String::new(),
            })),
            Err(err) => Ok(Response::new(pb::CallMessageResponse {
                ok: false,
                result: None,
                error: err,
            })),
        }
    }
}

fn expect_str<'a>(fn_name: &str, args: &'a [Value], idx: usize) -> Result<&'a str, String> {
    match args.get(idx) {
        Some(Value::String(s)) => Ok(s.as_str()),
        Some(other) => Err(format!(
            "{fn_name}: argument {} must be string, got {other:?}",
            idx + 1
        )),
        None => Err(format!("{fn_name}: missing argument {}", idx + 1)),
    }
}

fn handle_get(args: &[Value]) -> Result<Value, String> {
    let url = expect_str("curl:Get", args, 0)?;
    let output = Command::new("curl")
        .args(["-sS", "-L", url])
        .output()
        .map_err(|e| format!("failed to invoke curl: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl:Get failed: {}", stderr.trim()));
    }
    Ok(Value::str(
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

fn handle_post(args: &[Value]) -> Result<Value, String> {
    let url = expect_str("curl:Post", args, 0)?;
    let body = args
        .get(1)
        .map(|v| v.to_string())
        .unwrap_or_default();
    let output = Command::new("curl")
        .args(["-sS", "-L", "-X", "POST", "-d", &body, url])
        .output()
        .map_err(|e| format!("failed to invoke curl: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl:Post failed: {}", stderr.trim()));
    }
    Ok(Value::str(
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

fn handle_status(args: &[Value]) -> Result<Value, String> {
    let url = expect_str("curl:Status", args, 0)?;
    let null_dev = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let output = Command::new("curl")
        .args(["-sS", "-L", "-o", null_dev, "-w", "%{http_code}", url])
        .output()
        .map_err(|e| format!("failed to invoke curl: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl:Status failed: {}", stderr.trim()));
    }
    let code_str = String::from_utf8_lossy(&output.stdout);
    let code = code_str
        .trim()
        .parse::<i64>()
        .map_err(|e| format!("invalid HTTP status '{code_str}': {e}"))?;
    Ok(Value::Int(code))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut listen = "127.0.0.1:50052".to_string();
    let mut service_name = "ext.curl".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                if let Some(a) = args.get(i + 1) {
                    listen = a.clone();
                    i += 1;
                }
            }
            "--service" => {
                if let Some(s) = args.get(i + 1) {
                    service_name = s.clone();
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let addr: SocketAddr = listen.parse()?;
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    let endpoint = format!("http://{bound}");
    mutonse::mesh::register_service(&service_name, &endpoint);

    println!("muton-plugin-curl registered in Service Mesh as '{service_name}' ({endpoint})");
    println!("Use directly in muton script or REPL with:");
    println!("  import {service_name};");
    println!("  \"Hello, mutons!\" >> {service_name}:post(\"https://httpbin.org/post\") >> stdout;");

    let incoming = TcpListenerStream::new(listener);
    tonic::transport::Server::builder()
        .add_service(MutonPluginServer::new(CurlPluginService))
        .serve_with_incoming(incoming)
        .await?;

    mutonse::mesh::unregister_service(&service_name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn curl_plugin_serves_grpc_and_reports_unknown_selector() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bound = listener.local_addr().unwrap();
        let incoming = TcpListenerStream::new(listener);
        let _srv = tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(MutonPluginServer::new(CurlPluginService))
                .serve_with_incoming(incoming)
                .await;
        });

        let engine = Arc::new(mutonse::Engine::spawn());
        engine.mount_plugin("ext.curl", format!("http://{bound}"));

        let err = engine.run_source("ext.curl:unknown(\"https://example.com\");");
        assert!(err.is_err());
        assert!(err
            .unwrap_err()
            .to_string()
            .contains("unknown selector ':unknown'"));
    }
}

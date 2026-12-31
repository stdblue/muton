//! ADR-023: real transport failures (no canned gRPC statuses), observed from muton scripts.
//!
//! Lives in its own test binary because it sets `MUTON_CALL_TIMEOUT_MS` for the whole process.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Once};
use std::time::{Duration, Instant};

use mutonse::pb::muton_plugin_server::{MutonPlugin, MutonPluginServer};
use mutonse::{mesh, pb, Engine};

const CALL_TIMEOUT_MS: u64 = 1500;

fn init_env() {
    static INIT: Once = Once::new();
    // SAFETY: every test calls this first, so no other thread of this process reads the
    // environment before the one-time write has finished.
    INIT.call_once(|| unsafe {
        std::env::set_var("MUTON_CALL_TIMEOUT_MS", CALL_TIMEOUT_MS.to_string())
    });
}

/// Accepts every call, reports it, and never answers.
struct SilentPlugin {
    calls: Arc<AtomicUsize>,
    received: mpsc::Sender<()>,
}

#[tonic::async_trait]
impl MutonPlugin for SilentPlugin {
    async fn call_message(
        &self,
        _request: tonic::Request<pb::CallMessageRequest>,
    ) -> Result<tonic::Response<pb::CallMessageResponse>, tonic::Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _ = self.received.send(());
        std::future::pending().await
    }
}

struct Server {
    rt: tokio::runtime::Runtime,
    addr: SocketAddr,
    calls: Arc<AtomicUsize>,
    received: mpsc::Receiver<()>,
}

fn start_silent_plugin() -> Server {
    let calls = Arc::new(AtomicUsize::new(0));
    let (tx, received) = mpsc::channel();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = SilentPlugin {
        calls: Arc::clone(&calls),
        received: tx,
    };
    rt.spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(MutonPluginServer::new(svc))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await;
    });
    Server {
        rt,
        addr,
        calls,
        received,
    }
}

fn run_against(service: &str, addr: SocketAddr) -> String {
    mesh::register_service(service, &format!("http://{addr}"));
    let result = Engine::new("local").run_source(&format!(
        r#"
        import {service};
        import muton.http;
        retry(3) {{
            {service}:pay(100);
        }} recover (e) {{
            stdout << e.code << "|" << e.retryable << "|" << e.attempts << "|" << muton.http:is_unknown_outcome(e.code);
        }}
        "#
    ));
    mesh::unregister_service(service);
    result.unwrap().stdout
}

#[test]
fn grpc_peer_dying_mid_call_is_an_unknown_outcome() {
    init_env();
    let Server {
        rt,
        addr,
        calls,
        received,
    } = start_silent_plugin();
    // Once the request has arrived, tear the server down: its sockets close without a reply.
    let killer = std::thread::spawn(move || {
        received.recv().unwrap();
        rt.shutdown_background();
    });
    let service = format!("ext.v030_dying_{}", std::process::id());
    assert_eq!(run_against(&service, addr), "net.response_lost|false|1|true");
    killer.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn grpc_peer_that_never_answers_times_out() {
    init_env();
    let server = start_silent_plugin();
    let service = format!("ext.v030_silent_{}", std::process::id());
    let started = Instant::now();
    assert_eq!(run_against(&service, server.addr), "net.timeout|false|1|true");
    assert!(started.elapsed() >= Duration::from_millis(CALL_TIMEOUT_MS));
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    server.rt.shutdown_background();
}

#[test]
fn grpc_peer_frozen_before_http2_handshake_times_out() {
    init_env();
    // The kernel completes the TCP handshake; nobody ever reads the socket (like SIGSTOP).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let service = format!("ext.v030_frozen_{}", std::process::id());
    assert_eq!(
        run_against(&service, listener.local_addr().unwrap()),
        "net.timeout|false|1|true"
    );
}

fn http_once(chunks: &'static [&'static str]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut [0u8; 2048]);
        for c in chunks {
            let _ = s.write_all(c.as_bytes());
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    format!("http://{addr}")
}

#[test]
fn http_interim_responses_are_not_final() {
    let post = |url: String| {
        Engine::new("local")
            .run_source(&format!(
                r#"
                import muton.http;
                try {{ stdout << muton.http:post("{url}/pay", "100", 2000); }}
                recover (e) {{ stdout << e.code << "|" << muton.http:is_unknown_outcome(e.code); }}
                "#
            ))
            .unwrap()
            .stdout
    };
    // Separate packets, and several responses in one packet.
    assert_eq!(
        post(http_once(&[
            "HTTP/1.1 100 Continue\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        ])),
        "ok"
    );
    assert_eq!(
        post(http_once(&[
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        ])),
        "ok"
    );
    // Only an interim response, then a disconnect: the final outcome never arrived.
    assert_eq!(
        post(http_once(&["HTTP/1.1 100 Continue\r\n\r\n"])),
        "net.response_lost|true"
    );
}

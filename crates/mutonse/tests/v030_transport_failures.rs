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
        try {{
            {service}:pay(100);
        }} recover (e) {{
            stdout << e.code << "|" << e.retryable << "|" << muton.http:is_unknown_outcome(e.code);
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
    assert_eq!(run_against(&service, addr), "net.response_lost|true|true");
    killer.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn grpc_peer_that_never_answers_times_out() {
    init_env();
    let server = start_silent_plugin();
    let service = format!("ext.v030_silent_{}", std::process::id());
    let started = Instant::now();
    assert_eq!(run_against(&service, server.addr), "net.timeout|true|true");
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
        "net.timeout|true|true"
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

/// Runs `body` with `{service}` pointing at a plugin that never answers; returns stdout and elapsed.
fn run_with_silent_plugin(name: &str, body: &str) -> (String, Duration, usize) {
    init_env();
    let server = start_silent_plugin();
    let service = format!("ext.v031_{name}_{}", std::process::id());
    mesh::register_service(&service, &format!("http://{}", server.addr));
    let started = Instant::now();
    let result = Engine::new("local").run_source(&body.replace("{service}", &service));
    let elapsed = started.elapsed();
    mesh::unregister_service(&service);
    server.rt.shutdown_background();
    (result.unwrap().stdout, elapsed, server.calls.load(Ordering::SeqCst))
}

#[test]
fn within_limits_grpc_calls_made_through_funcs() {
    // The callback calls a func; the inner, longer limit must not extend the outer one.
    let (out, elapsed, calls) = run_with_silent_plugin(
        "nested",
        r#"
        import {service};
        import muton.net;
        func pay(amount) { return {service}:pay(amount); }
        retry(3) {
            muton.net:within(200, func () {
                return muton.net:within(60000, func () { return pay(100); });
            });
        } recover (e) { stdout << e.code << "|" << e.retryable << "|" << e.attempts; }
        "#,
    );
    // Each attempt starts a new limit and sends the request again, although its outcome is unknown.
    assert_eq!(out, "net.timeout|true|3");
    assert_eq!(calls, 3);
    assert!(elapsed < Duration::from_millis(CALL_TIMEOUT_MS), "{elapsed:?}");
}

#[test]
fn within_limit_ends_with_its_callback() {
    // The call after `within` is only bound by MUTON_CALL_TIMEOUT_MS.
    let (out, elapsed, calls) = run_with_silent_plugin(
        "scope",
        r#"
        import {service};
        import muton.net;
        try { muton.net:within(100, func () { return {service}:pay(1); }); }
        recover (e) { stdout << e.code << ";"; }
        try { {service}:pay(2); }
        recover (e) { stdout << e.code; }
        "#,
    );
    assert_eq!(out, "net.timeout;net.timeout");
    assert_eq!(calls, 2);
    assert!(elapsed >= Duration::from_millis(CALL_TIMEOUT_MS + 100), "{elapsed:?}");
}

#[test]
fn within_limit_is_shared_by_http_calls() {
    let slow = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let mut s = s.unwrap();
                let _ = s.read(&mut [0u8; 2048]);
                std::thread::sleep(Duration::from_millis(250));
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        format!("http://{addr}/")
    };
    let url = slow();
    let out = Engine::new("local")
        .run_source(&format!(
            r#"
            import muton.http;
            import muton.net;
            stdout << muton.net:within(2000, func () {{ return muton.http:get("{url}", 1000); }}) << ";";
            try {{
                muton.net:within(400, func () {{
                    muton.http:get("{url}", 1000);
                    return muton.http:get("{url}", 1000);
                }});
            }} recover (e) {{ stdout << e.code; }}
            "#
        ))
        .unwrap();
    assert_eq!(out.stdout, "ok;net.timeout");
}

/// ADR-024 section 4: `retry(N)` runs as written, repeating requests that already succeeded.
#[test]
fn retry_repeats_succeeded_requests_unless_the_script_separates_them() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&hits);
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = s.unwrap();
            let _ = s.read(&mut [0u8; 2048]);
            served.fetch_add(1, Ordering::SeqCst);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
    });
    let run = |body: &str| {
        hits.store(0, Ordering::SeqCst);
        let out = Engine::new("local")
            .run_source(&format!(
                r#"
                import muton.http;
                import muton.net;
                import muton.time;
                state {{ var sent = false; }}
                func pay() {{ return muton.http:post("http://{addr}/", "100", 5000); }}
                func pay_once() {{ if (!state.sent) {{ pay(); state.sent = true; }} }}
                // Exhausts the limit first, so this request is never sent.
                func too_late() {{ muton.time:sleep_ms(400); return pay(); }}
                {body}
                "#
            ))
            .unwrap();
        (out.stdout, hits.load(Ordering::SeqCst))
    };
    let expect = |s: &str, n: usize| (s.to_string(), n);

    assert_eq!(
        run(r#"retry(3) { muton.net:within(300, func () { pay(); return too_late(); }); }
               recover (e) { stdout << e.code << "|" << e.attempts; }"#),
        expect("net.connect_timeout|3", 3)
    );
    // A variable set inside `retry` is rolled back with the failed attempt.
    assert_eq!(
        run(r#"retry(3) { muton.net:within(300, func () { pay_once(); return too_late(); }); }
               recover (e) { stdout << e.attempts << "|" << state.sent; }"#),
        expect("3|false", 3)
    );
    assert_eq!(
        run(r#"var receipt = "";
               retry(3) { receipt = muton.net:within(300, func () { return pay(); }); }
               retry(3) { muton.net:within(300, func () { return too_late(); }); }
               recover (e) { stdout << e.attempts << "|" << receipt; }"#),
        expect("3|ok", 1)
    );
}

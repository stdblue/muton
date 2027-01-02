//! Lifetime rules of ADR-027 seen from outside the engine: names that are created again after
//! `:dispose`, runs of other clients against the REPL history, `--oneshot`, and the resident engine.

use std::sync::Arc;
use std::time::Duration;

use mutonse::value::Value;
use mutonse::{Engine, EngineError};

fn repl(e: &Engine, src: &str) -> String {
    e.run_interactive(src)
        .unwrap_or_else(|err| panic!("{src}: {err}"))
        .stdout
}

fn code(err: EngineError) -> String {
    match err {
        EngineError::Runtime(e) => e.code.to_string(),
        EngineError::Blocks(errors) if errors.len() == 1 => errors[0].code.to_string(),
        other => panic!("expected a runtime error, got {other:?}"),
    }
}

#[test]
fn a_disposed_name_can_be_created_again() {
    let e = Engine::new("eng");
    repl(&e, "var x = 1;");
    e.dispose_boundary("x").unwrap();
    repl(&e, "var x = 5;");
    repl(&e, "x = x + 1;");
    assert_eq!(repl(&e, "stdout << x;"), "6");

    repl(&e, "var o.b = 1;");
    e.dispose_boundary("o").unwrap();
    repl(&e, "var o.b = 3;");
    assert_eq!(repl(&e, "stdout << o.b;"), "3");

    // Only a part of the disposed boundary is created again.
    repl(&e, "warding a.b { var n = 1; } warding a.c { var n = 1; }");
    e.dispose_boundary("a").unwrap();
    repl(&e, "warding a.b { var n = 7; }");
    repl(&e, "a.b.n = 8;");
    assert_eq!(repl(&e, "stdout << a.b.n;"), "8");
    assert!(e.run_interactive("stdout << a.c.n;").is_err());

    // A boundary declared without values.
    repl(&e, "warding empty { var old = 1; }");
    e.dispose_boundary("empty").unwrap();
    repl(&e, "warding empty { }");
    repl(&e, "empty.n = 4;");
    assert_eq!(repl(&e, "stdout << empty.n;"), "4");
}

#[test]
fn undo_and_redo_cross_a_disposal_and_a_new_generation() {
    let e = Engine::new("eng");
    repl(&e, "warding s { var n = 1; func g() { return n; } }");
    e.dispose_boundary("s").unwrap();
    repl(&e, "warding s { var n = 7; }");
    assert!(e.undo());
    assert!(e.run_interactive("stdout << s.n;").is_err());
    assert!(e.undo());
    assert_eq!(repl(&e, "stdout << s:g();"), "1");
    assert!(e.redo() && e.redo());
    repl(&e, "s.n = 9;");
    assert_eq!(repl(&e, "stdout << s.n;"), "9");
}

#[test]
fn a_run_in_progress_fails_instead_of_bringing_back_a_disposed_boundary() {
    for recreate in [false, true] {
        let e = Arc::new(Engine::new("eng"));
        e.run_source("public warding app.s { var n = 0; func set(v) { n = v; } }")
            .unwrap();
        let runner = Arc::clone(&e);
        let run = std::thread::spawn(move || {
            runner.run_source(
                "var i = 0; { while (i < 60000) { i = i + 1; } } { var done = i; app.s:set(done); }",
            )
        });
        std::thread::sleep(Duration::from_millis(100));
        e.dispose_boundary("app.s").unwrap();
        if recreate {
            e.run_source("public warding app.s { var n = 5; func set(v) { n = v; } }")
                .unwrap();
        }
        // Without a new generation the member does not even resolve.
        let expected_code = if recreate { "lifetime.disposed" } else { "name.undefined" };
        assert_eq!(code(run.join().unwrap().unwrap_err()), expected_code);
        let expected = recreate.then_some(Value::Int(5));
        assert_eq!(e.read("mutonse.eng.app.s.n"), expected);
        assert_eq!(e.active_lock_count(), 0);
    }
}

#[test]
fn undo_does_not_roll_back_what_other_runs_confirmed() {
    let e = Engine::new("eng");
    repl(&e, "var x = 1;");
    e.run_source("public warding app.s { var n = 1; var gone = 1; }")
        .unwrap();
    repl(&e, "x = 2;");
    e.run_source("{ app.s.n = 2; app.s:delete(\"gone\"); app.s:freeze; }")
        .unwrap();

    for expected in ["1", ""] {
        assert!(e.undo());
        if !expected.is_empty() {
            assert_eq!(e.read("mutonse.eng.repl.x"), Some(Value::Int(1)));
        }
        assert_eq!(e.read("mutonse.eng.app.s.n"), Some(Value::Int(2)));
        assert_eq!(e.read("mutonse.eng.app.s.gone"), None);
        assert!(e.run_source("{ app.s.n = 3; }").is_err(), "must stay frozen");
    }
    assert_eq!(e.read("mutonse.eng.repl.x"), None);
    assert!(!e.undo());

    // A run between Undo and Redo keeps the redo versions.
    e.run_source("public warding other { var z = 1; }").unwrap();
    assert!(e.redo() && e.redo());
    assert_eq!(e.read("mutonse.eng.repl.x"), Some(Value::Int(2)));
    assert_eq!(e.read("mutonse.eng.other.z"), Some(Value::Int(1)));
}

#[test]
fn undo_of_a_disposal_still_works_after_an_unrelated_run() {
    let e = Engine::new("eng");
    e.run_source("public warding app.s { var n = 1; func g() { return n; } }")
        .unwrap();
    e.dispose_boundary("app.s").unwrap();
    e.run_source("public warding other { var z = 1; }").unwrap();
    assert!(e.undo());
    assert_eq!(repl(&e, "stdout << app.s:g();"), "1");
    repl(&e, "app.s.n = 42;");
    assert_eq!(e.read("mutonse.eng.app.s.n"), Some(Value::Int(42)));
    assert_eq!(e.read("mutonse.eng.other.z"), Some(Value::Int(1)));
}

#[test]
fn undo_does_not_mix_the_old_generation_into_one_another_run_created() {
    let e = Engine::new("eng");
    e.run_source("public warding app.s { var n = 1; var old = 1; func g() { return \"old\"; } }")
        .unwrap();
    e.dispose_boundary("app.s").unwrap();
    e.run_source("public warding app.s { var n = 2; func g() { return \"new\"; } }")
        .unwrap();
    e.undo();
    assert_eq!(e.read("mutonse.eng.app.s.n"), Some(Value::Int(2)));
    assert_eq!(e.read("mutonse.eng.app.s.old"), None);
    assert_eq!(repl(&e, "stdout << app.s:g();"), "new");
}

#[test]
fn oneshot_rejects_every_kind_of_file_local_reference() {
    let dir = std::env::temp_dir().join(format!("muton_v040_inc_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.mtn"), "var v = 1; func h() { return v; }").unwrap();
    let main = dir.join("main.mtn");
    let refused = [
        "func helper() { return 9; } public warding app.k { func g() { return helper(); } }",
        "func helper(x) { return x; } public warding app.k { func g(xs) { return xs >> map(helper); } }",
        "func helper() { return 9; } public shared warding sh { func g() { if (true) { return helper(); } return 0; } }",
        "warding lib \"lib.mtn\"; public warding app.k { func g() { return lib:h(); } }",
    ];
    for src in refused {
        let e = Engine::new("eng");
        std::fs::write(&main, src).unwrap();
        let err = e.run_file_oneshot(&main).expect_err(src);
        assert_eq!(code(err), "lifetime.dangling_reference", "{src}");
        assert!(e.snapshot().is_empty(), "{src}");
    }

    // Names of its own, and references that end together with the run.
    let e = Engine::new("eng");
    let out = e
        .run_source_oneshot(
            r#"
            func helper() { return 9; }
            func calc(x) { return x * 2; }
            var seed = 3;
            public warding app.k {
                var n = calc(seed);
                func helper() { return n; }
                func g(calc) { return helper() + calc; }
            }
            stdout << app.k:g(1);
            "#,
        )
        .unwrap();
    assert_eq!(out.stdout, "7");
    assert_eq!(repl(&e, "stdout << app.k:g(1);"), "7");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn attached_oneshot_runs_leave_nothing_temporary() {
    let e = Arc::new(Engine::new(format!("v040_os_{}", std::process::id())));
    let (endpoint, _server) = e.serve_grpc_endpoint("127.0.0.1:0").await.unwrap();
    let token = mutonse::auth::read_token_file(&e.id);
    let mut c = mutonse::mesh::RemoteClient::connect_with_token(&endpoint, token.as_deref())
        .await
        .unwrap();
    c.exec_snippet("public warding app.total { var n = 0; }", false)
        .await
        .unwrap();
    for _ in 0..200 {
        c.exec_snippet_oneshot("var tmp = 1; func f() { return 1; } { app.total.n = app.total.n + tmp; }")
            .await
            .unwrap();
    }
    let err = c.exec_snippet_oneshot("var tmp = 1; { tmp = 2; } bail \"x\";").await;
    assert!(err.unwrap_err().contains('x'));
    let snap = e.snapshot();
    assert_eq!(snap.len(), 1, "{snap:?}");
    assert_eq!(snap.values().next(), Some(&Value::Int(200)));
    assert_eq!(e.history_len(), 1);
    assert_eq!(e.active_lock_count(), 0);
}

/// Start a resident `muton_se`, keep saving from a client, and stop it with `signal`.
#[cfg(unix)]
mod resident {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    fn start(id: &str, state: &std::path::Path) -> Child {
        let mut child = Command::new(env!("CARGO_BIN_EXE_muton_se"))
            .args(["--permanent", "--engine-id", id, "--listen", "127.0.0.1:0", "--state"])
            .arg(state)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains("listening")));
        std::thread::spawn(move || lines.for_each(drop));
        child
    }

    fn signal(child: &Child, name: &str) {
        let ok = Command::new("kill")
            .args([name, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(ok.success());
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("muton_v040_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn read_back(state: &std::path::Path) -> Engine {
        let e = Engine::new("reader");
        e.load_state(state).unwrap();
        e
    }

    async fn client(id: &str) -> mutonse::mesh::RemoteClient {
        mutonse::mesh::RemoteClient::connect_with_token(id, None)
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sigterm_saves_the_state() {
        let d = dir("term");
        let state = d.join("s.bin");
        let id = format!("v040_term_{}", std::process::id());
        let mut child = start(&id, &state);
        client(&id)
            .await
            .exec_snippet("public shared warding late { var z = 9; }", false)
            .await
            .unwrap();
        // Scripts that never end must not keep the engine from saving and stopping.
        for _ in 0..3 {
            let mut busy = client(&id).await;
            tokio::spawn(async move {
                let _ = busy.exec_snippet("var i = 0; while (true) { i = i + 1; }", false).await;
            });
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        signal(&child, "-TERM");
        let mut status = None;
        for _ in 0..150 {
            status = child.try_wait().unwrap();
            if status.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = child.kill();
        assert!(status.expect("did not stop after SIGTERM").success());
        assert_eq!(read_back(&state).read("late.z"), Some(Value::Int(9)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Completion condition of v0.4.0: a kill around a save never shows half of a cell and never
    /// loses a change whose save was acknowledged.
    #[tokio::test(flavor = "multi_thread")]
    async fn kill_during_saves_keeps_acknowledged_cells_whole() {
        let d = dir("kill");
        let state = d.join("s.bin");
        let mut last = 0i64;
        for round in 0..5u64 {
            let id = format!("v040_kill_{}_{round}", std::process::id());
            let mut child = start(&id, &state);
            let mut c = client(&id).await;
            if round == 0 {
                c.exec_snippet("public shared warding k { var a = 0; var b = 0; }", false)
                    .await
                    .unwrap();
            }
            let acked = Arc::new(std::sync::atomic::AtomicI64::new(last));
            let writer = {
                let acked = Arc::clone(&acked);
                tokio::spawn(async move {
                    for i in last + 1.. {
                        let src = format!("{{ k.a = {i}; k.b = {i}; }}");
                        if let Err(err) = c.exec_snippet(&src, false).await {
                            return err;
                        }
                        if let Err(err) = c.exec_command(":save").await {
                            return err;
                        }
                        acked.store(i, std::sync::atomic::Ordering::SeqCst);
                    }
                    unreachable!()
                })
            };
            // How long a save takes depends on the disk, so wait for the first one and only then
            // pick the moment to kill. A writer that stops earlier has hit a real error.
            for _ in 0..3000 {
                if acked.load(std::sync::atomic::Ordering::SeqCst) > last || writer.is_finished() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(round * 37)).await;
            let stopped_early = writer.is_finished();
            child.kill().unwrap();
            child.wait().unwrap();
            let err = writer.await.unwrap();
            assert!(!stopped_early, "round {round}: failed before the kill: {err}");
            let e = read_back(&state);
            let (a, b) = (e.read("k.a"), e.read("k.b"));
            assert_eq!(a, b);
            let Some(Value::Int(a)) = a else {
                panic!("round {round}: {a:?}")
            };
            let acked = acked.load(std::sync::atomic::Ordering::SeqCst);
            assert!(acked > last, "round {round}: no save finished within 30 seconds");
            assert!(a >= acked, "round {round}: saved {acked}, restored {a}");
            last = a;
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

//! `muton_se` — muton script execution environment & gRPC object server.
//!
//! Execution modes:
//! - One-shot script execution (default):
//!     `muton_se <file.mtn>` (shorthand for `muton_se --load <file.mtn>`)
//! - Permanent server mode:
//!     `muton_se --permanent [--profile <name>] [--listen <host:port>]`
//! - Boot script + server mode:
//!     `muton_se --permanent --load <file.mtn>` (or `muton_se --permanent <file.mtn>`)
//!   Executes the script(s), then serves over gRPC until Ctrl+C or `muton_cli stop`.

use std::env;
use std::process;
use std::sync::Arc;

use mutonse::config::RuntimeConfig;
use mutonse::jit::ExecutionMode;
use mutonse::{Engine, ENGINE_VERSION};

fn print_usage() {
    eprintln!("muton_se v{ENGINE_VERSION} — muton script execution environment");
    eprintln!("Usage:");
    eprintln!("  muton_se [options] [<file.mtn>...]");
    eprintln!("  muton_se --permanent [options] [--load <file.mtn>]");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --load <file.mtn>      Execute a script file (positional <file> is shorthand for --load; repeatable)");
    eprintln!("  --permanent            Stay running in gRPC server mode until Ctrl+C / :shutdown");
    eprintln!("  --profile <name>       Load or create launch profile (default: 'default' in --permanent mode)");
    eprintln!("  --engine-id <id>       Override mutonse engine ID");
    eprintln!("  --listen <endpoint>    gRPC bind endpoint for --permanent mode (default: pipe://muton_se_<id>)");
    eprintln!("                         Supports pipe://<name>, \\\\.\\pipe\\<name>, unix://<path>, or <host:port>");
    eprintln!("  --mode <interp|jit>    Execution mode (default: interpreter)");
    eprintln!("  --jit                  Shorthand for --mode jit");
    eprintln!("  --state <file>         Explicit root state snapshot file");
    eprintln!("  --state-dir <dir>      Directory for per-engine state files (<dir>/<engine_id>.bin)");
    eprintln!("                         (default: per-user muton state dir or MUTON_STATE_DIR)");
    eprintln!("  --history-limit <n>    Undo history entries to keep (default: 100, 0 = no limit)");
    eprintln!("  --no-state             Disable startup state restore and shutdown auto-save");
    eprintln!("  --search-path <dir>    Add a module search directory (repeatable)");
    eprintln!("  --peer <url|id>        Connect to a peer muton_se in --permanent mode (repeatable)");
    eprintln!("  -v, --verbose          Enable verbose (debug) event logging and echo to stderr");
    eprintln!("  -vv                    Enable trace event logging and echo to stderr");
    eprintln!("  -q, --quiet            Disable event logging (log_level = off)");
    eprintln!("  --log-level <level>    Set log level (off|error|warn|info|debug|trace)");
    eprintln!("  --log-file <path|none> Set event log file path (default: <user_data_dir>/logs/<id>.log)");
    eprintln!("  -h, --help             Show this help message");
}

/// The main thread has only 1 MB of stack on Windows, and parsing and freeing deep scripts and
/// values (within the engine's nesting limits) needs more, here and on the gRPC worker threads.
const STACK_BYTES: usize = 16 * 1024 * 1024;

fn main() {
    let server = std::thread::Builder::new()
        .name("main".to_string())
        .stack_size(STACK_BYTES)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(STACK_BYTES)
                .build()
                .expect("failed to build tokio runtime")
                .block_on(run())
        })
        .expect("failed to start the engine thread");
    if server.join().is_err() {
        // The panic message is already printed.
        process::exit(101);
    }
}

async fn run() {
    let args: Vec<String> = env::args().skip(1).collect();

    // First pass: check for --help, --profile, and --permanent so CLI flags can override profile values.
    let mut profile_name: Option<String> = None;
    let mut permanent_flag = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return;
            }
            "--profile" => {
                i += 1;
                let Some(name) = args.get(i) else {
                    eprintln!("error: missing profile name after '--profile'");
                    process::exit(1);
                };
                profile_name = Some(name.clone());
            }
            "--permanent" => {
                permanent_flag = true;
            }
            _ => {}
        }
        i += 1;
    }

    let mut cfg = if let Some(ref name) = profile_name {
        match RuntimeConfig::load_or_create_profile(name) {
            Ok((c, _created)) => c,
            Err(err) => {
                eprintln!("error: {err}");
                process::exit(1);
            }
        }
    } else if permanent_flag {
        match RuntimeConfig::load_or_create_profile(mutonse::auth::DEFAULT_PROFILE_NAME) {
            Ok((c, _created)) => c,
            Err(err) => {
                eprintln!("error: {err}");
                process::exit(1);
            }
        }
    } else {
        RuntimeConfig::default()
    };

    // Second pass: apply CLI overrides & positional script files (shorthand for `--load`).
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
            }
            "--permanent" => {
                cfg.permanent = true;
            }
            "--load" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing script path after '--load'");
                    process::exit(1);
                };
                cfg.load_scripts.push(v.clone());
            }
            "--engine-id" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing value after '--engine-id'");
                    process::exit(1);
                };
                cfg.engine_id = Some(v.clone());
            }
            "--listen" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing value after '--listen'");
                    process::exit(1);
                };
                cfg.listen = Some(v.clone());
            }
            "--jit" => cfg.mode = ExecutionMode::LlvmJit,
            "--mode" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing value after '--mode'");
                    process::exit(1);
                };
                match v.to_ascii_lowercase().as_str() {
                    "interpreter" | "interp" => cfg.mode = ExecutionMode::Interpreter,
                    "jit" | "llvm" | "llvm-jit" => cfg.mode = ExecutionMode::LlvmJit,
                    other => {
                        eprintln!("error: unknown mode '{other}' (expected 'interpreter' or 'jit')");
                        process::exit(1);
                    }
                }
            }
            "--state" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing path after '--state'");
                    process::exit(1);
                };
                cfg.no_state = false;
                cfg.state_file = Some(v.clone());
            }
            "--state-dir" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing directory after '--state-dir'");
                    process::exit(1);
                };
                cfg.no_state = false;
                cfg.state_dir = Some(v.clone());
            }
            "--history-limit" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing number after '--history-limit'");
                    process::exit(1);
                };
                match mutonse::config::parse_history_limit(v) {
                    Ok(n) => cfg.history_limit = Some(n),
                    Err(err) => {
                        eprintln!("error: {err}");
                        process::exit(1);
                    }
                }
            }
            "--no-state" => {
                cfg.no_state = true;
                cfg.state_file = None;
            }
            "--search-path" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing directory after '--search-path'");
                    process::exit(1);
                };
                cfg.search_paths.push(v.clone());
            }
            "--peer" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing peer endpoint after '--peer'");
                    process::exit(1);
                };
                cfg.peers.push(v.clone());
            }
            "-v" | "--verbose" => {
                cfg.verbose = true;
                if cfg.log_level.is_none() {
                    cfg.log_level = Some(mutonse::event_log::LogLevel::Debug);
                }
            }
            "-vv" => {
                cfg.verbose = true;
                cfg.log_level = Some(mutonse::event_log::LogLevel::Trace);
            }
            "-q" | "--quiet" => {
                cfg.verbose = false;
                cfg.log_level = Some(mutonse::event_log::LogLevel::Off);
            }
            "--log-level" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing level after '--log-level'");
                    process::exit(1);
                };
                match mutonse::event_log::LogLevel::parse(v) {
                    Ok(lv) => cfg.log_level = Some(lv),
                    Err(err) => {
                        eprintln!("error: {err}");
                        process::exit(1);
                    }
                }
            }
            "--log-file" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: missing path after '--log-file'");
                    process::exit(1);
                };
                if v.eq_ignore_ascii_case("none") {
                    cfg.no_log_file = true;
                    cfg.log_file = None;
                } else {
                    cfg.no_log_file = false;
                    cfg.log_file = Some(v.clone());
                }
            }
            other if other.starts_with('-') => {
                eprintln!("error: unknown option '{other}'");
                print_usage();
                process::exit(1);
            }
            positional_file => {
                // Default positional file argument is shorthand for `--load <file>`.
                cfg.load_scripts.push(positional_file.to_string());
            }
        }
        i += 1;
    }

    if !cfg.permanent && cfg.load_scripts.is_empty() {
        print_usage();
        process::exit(1);
    }

    let engine = Arc::new(match cfg.engine_id {
        Some(ref id) => Engine::with_mode(id.clone(), cfg.mode),
        None => Engine::spawn_with_mode(cfg.mode),
    });

    cfg.apply_history_limit(&engine);
    for dir in &cfg.search_paths {
        engine.add_search_path(dir);
    }

    let eff_log_level = cfg.resolve_log_level();
    engine.set_log_level(eff_log_level);
    engine.set_log_echo_stderr(cfg.verbose);
    if let Some(log_path) = cfg.resolve_log_file(&engine.id, cfg.permanent) {
        if let Err(err) = engine.set_log_file(Some(log_path)) {
            eprintln!("warning: failed to configure log file: {err}");
        }
    }
    engine.log_event(
        mutonse::event_log::LogLevel::Info,
        "lifecycle",
        format!(
            "muton_se v{ENGINE_VERSION} started (id={}, owner={}, mode={:?}, log_level={})",
            engine.id,
            engine.owner().id,
            engine.mode(),
            eff_log_level
        ),
    );

    let resolved_state_file = cfg.resolve_state_file(&engine.id);

    if let Some(ref sf) = resolved_state_file {
        match engine.enable_state_file(sf) {
            Ok(n) if n > 0 && cfg.permanent => {
                println!(
                    "muton_se: restored {n} root object(s) from {}",
                    sf.display()
                );
            }
            Ok(_) => {}
            // ADR-026: running without the saved funcs and consts would leave the state unguarded.
            Err(err) => {
                eprintln!(
                    "error: failed to restore state from '{}': {err}\n  hint: the file was not changed; start empty with '--no-state'",
                    sf.display()
                );
                process::exit(1);
            }
        }
    }

    // Execute any `--load` (or positional) script files first.
    let mut exit_code = 0;
    for script in &cfg.load_scripts {
        match engine.run_file(script) {
            Ok(out) => {
                exit_code = out.exit_code.unwrap_or(0);
                if !out.stdout.is_empty() {
                    print!("{}", out.stdout);
                }
                if !out.stderr.is_empty() {
                    eprint!("{}", out.stderr);
                }
            }
            Err(err) => {
                eprintln!("{err}");
                // The blocks that did commit stay committed (ADR-025).
                if let Some(ref sf) = resolved_state_file {
                    if engine.has_state() {
                        if let Err(err) = engine.save_state(sf) {
                            eprintln!("error: failed to save state to '{}': {err}", sf.display());
                        }
                    }
                }
                process::exit(1);
            }
        }
    }

    // One-shot mode: exit cleanly after executing script(s) (state auto-saves on Drop / explicit save).
    if !cfg.permanent {
        if let Some(ref sf) = resolved_state_file {
            if let Err(err) = engine.save_state(sf) {
                eprintln!(
                    "warning: failed to save state to '{}': {err}",
                    sf.display()
                );
            }
        }
        if exit_code != 0 {
            process::exit(exit_code as i32);
        }
        return;
    }

    // Listen before the engine is announced, so that an early stop request is not lost.
    let stop_signal = match stop_signal() {
        Ok(signal) => signal,
        Err(err) => {
            eprintln!("error: failed to listen for stop signals: {err}");
            process::exit(1);
        }
    };

    // Permanent server mode: expose over gRPC (default: `pipe://muton_se_<id>`) and wait for Ctrl+C.
    let listen_target = cfg
        .listen
        .clone()
        .unwrap_or_else(|| mutonse::mesh::default_pipe_endpoint(&engine.id));

    let (bound_endpoint, server_handle) = match engine.serve_grpc_endpoint(&listen_target).await {
        Ok(res) => res,
        Err(err) => {
            eprintln!("error: failed to start muton_se gRPC server: {err}");
            process::exit(1);
        }
    };

    for peer in &cfg.peers {
        match engine.connect_peer(peer).await {
            Ok(info) => println!(
                "muton_se: connected to peer mutonse.{} ({})",
                info.engine_id, info.endpoint
            ),
            Err(err) => eprintln!("warning: failed to connect to peer '{peer}': {err}"),
        }
    }

    println!(
        "muton_se v{ENGINE_VERSION} listening on {bound_endpoint} (id: {}, mode: {:?})",
        engine.id,
        engine.mode()
    );
    if mutonse::mesh::is_pipe_endpoint(&bound_endpoint) {
        println!("Attach with: muton_cli attach {}", engine.id);
    } else {
        println!("Attach with: muton_cli attach {bound_endpoint}");
    }
    println!("Press Ctrl+C or run 'muton_cli stop {}' to stop.", engine.id);

    tokio::select! {
        _ = stop_signal => engine.request_shutdown(),
        _ = engine.wait_for_shutdown() => {}
    }

    println!("\nmuton_se: shutting down...");
    // Wait briefly for in-flight RPCs (including the :shutdown response) to drain cleanly.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), server_handle).await;
    let saved = engine.graceful_shutdown().await;
    match (saved, &resolved_state_file) {
        (Err(err), _) => {
            eprintln!("error: {err}");
            process::exit(1);
        }
        (Ok(()), Some(sf)) => println!("muton_se: state saved to {}", sf.display()),
        (Ok(()), None) => {}
    }
    // The state is saved. Do not wait for scripts that are still running: they may never end.
    process::exit(0);
}

/// Completes when the process is asked to stop: Ctrl+C, and SIGTERM (`kill`, systemd, containers).
#[cfg(unix)]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Completes when the process is asked to stop: Ctrl+C, Ctrl+Break, closing the console window,
/// and system shutdown.
#[cfg(windows)]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::windows;
    let mut ctrl_c = windows::ctrl_c()?;
    let mut ctrl_break = windows::ctrl_break()?;
    let mut ctrl_close = windows::ctrl_close()?;
    let mut ctrl_shutdown = windows::ctrl_shutdown()?;
    Ok(async move {
        tokio::select! {
            _ = ctrl_c.recv() => {}
            _ = ctrl_break.recv() => {}
            _ = ctrl_close.recv() => {}
            _ = ctrl_shutdown.recv() => {}
        }
    })
}

mod repl;

use std::env;
use std::fs;
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use muton_lang::uml::{UmlFormat, UmlKind};

fn print_usage() {
    eprintln!(
        "muton_cli v{} (The Multi-Threaded Object Notation)",
        mutonse::ENGINE_VERSION
    );
    eprintln!("Usage:");
    eprintln!("  muton_cli [--profile <name>] [--permanent] [-v|--verbose] [--token <token>]");
    eprintln!("  muton_cli ps");
    eprintln!("  muton_cli profiles");
    eprintln!("  muton_cli attach [--token <token>] <ID | pipe://... | http://host:port>");
    eprintln!("  muton_cli stop   [--profile <name>] [--token <token>] [<ID | endpoint>... | --all]");
    eprintln!("  muton_cli logs   [--profile <name>] [--token <token>] [-n <count>] [<ID | endpoint>]");
    eprintln!("  muton_cli repl   [--profile <name>] [--attach <ID|url>] [--token <token>] [--jit] [--engine-id <id>] [--public [host:port]] [--listen <host:port>] [--history-limit <n>] [--state <file> | --state-dir <dir> | --no-state]");
    eprintln!("  muton_cli run    [--oneshot] [--profile <name>] [--attach <ID|url>] [--token <token>] [--jit] [--engine-id <id>] [--state <file> | --state-dir <dir> | --no-state] <file | -e source>");
    eprintln!("  muton_cli parse  <file | -e source>");
    eprintln!("  muton_cli ir     <file | -e source>");
    eprintln!("  muton_cli uml    [--kind object|sequence|dag] [--format mermaid|plantuml] <file | -e source>");
}

/// ADR-026: running without the saved funcs and consts would leave the state unguarded.
fn exit_on_restore_failure(state_file: &std::path::Path, err: &str) -> ! {
    eprintln!(
        "error: failed to restore state from '{}': {err}\n  hint: the file was not changed; start empty with '--no-state'",
        state_file.display()
    );
    process::exit(1);
}

/// Save what the script committed before `process::exit`, which skips the save on drop.
/// Returns false if there was something to save and it failed.
fn save_confirmed_state(engine: &mutonse::Engine, state_file: Option<&std::path::Path>) -> bool {
    let Some(path) = state_file.filter(|_| engine.has_state()) else {
        return true;
    };
    match engine.save_state(path) {
        Ok(_) => true,
        Err(err) => {
            eprintln!("error: failed to save state to '{}': {err}", path.display());
            false
        }
    }
}

fn read_source(args: &[String]) -> String {
    match args.first().map(String::as_str) {
        Some("-e") => match args.get(1) {
            Some(code) => code.clone(),
            None => {
                eprintln!("error: missing source string after '-e'");
                process::exit(1);
            }
        },
        Some(path) => match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                eprintln!("error: failed to read '{path}': {err}");
                process::exit(1);
            }
        },
        None => {
            eprintln!("error: missing file path or '-e <source>'");
            process::exit(1);
        }
    }
}

fn resolve_muton_se_binary() -> std::path::PathBuf {
    let bin_name = if cfg!(windows) {
        "muton_se.exe"
    } else {
        "muton_se"
    };
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    std::path::PathBuf::from(bin_name)
}

fn spawn_muton_se_for_profile(
    profile_name: &str,
    engine_id: &str,
    verbose: bool,
) -> Result<String, String> {
    let bin = resolve_muton_se_binary();

    let mut cmd = Command::new(&bin);
    cmd.arg("--permanent")
        .arg("--profile")
        .arg(profile_name)
        .arg("--engine-id")
        .arg(engine_id);
    if verbose {
        cmd.arg("--verbose");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS so Ctrl+C in CLI doesn't kill the server
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    cmd.spawn().map_err(|e| {
        format!(
            "failed to launch '{}' (--permanent --profile {}): {e}",
            bin.display(),
            profile_name
        )
    })?;

    // Wait for `pipe://muton_se_<engine_id>` to become visible
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if mutonse::mesh::list_local_pipe_ids()
            .iter()
            .any(|id| id == engine_id)
        {
            return Ok(engine_id.to_string());
        }
        thread::sleep(Duration::from_millis(50));
    }

    Err(format!(
        "timed out waiting for muton_se '{engine_id}' pipe to start"
    ))
}

fn launch_profile_session(
    profile_name: &str,
    force_permanent: bool,
    verbose: bool,
    token: Option<&str>,
) {
    let (cfg, created) = match mutonse::config::RuntimeConfig::load_or_create_profile(profile_name) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("error: {err}");
            process::exit(1);
        }
    };
    let engine_id = cfg
        .engine_id
        .clone()
        .unwrap_or_else(mutonse::Engine::generate_id);
    if created {
        println!(
            "Created profile '{profile_name}' (engine_id: {engine_id})."
        );
    }

    let running = mutonse::mesh::list_local_pipe_ids();
    if running.iter().any(|id| id == &engine_id) {
        // Already running -> attach without auto-stopping on exit.
        repl::run_remote_repl(&engine_id, token, false);
        return;
    }

    let keep_permanent = force_permanent || cfg.permanent;
    if keep_permanent {
        println!("Starting permanent muton_se for profile '{profile_name}' ({engine_id})...");
    } else {
        println!("Starting muton_se for profile '{profile_name}' ({engine_id})...");
    }
    match spawn_muton_se_for_profile(profile_name, &engine_id, verbose) {
        Ok(id) => repl::run_remote_repl(&id, token, !keep_permanent),
        Err(err) => {
            eprintln!("error: {err}");
            process::exit(1);
        }
    }
}

/// The main thread has only 1 MB of stack on Windows. Parsing and freeing deep scripts and values
/// (within the engine's nesting limits) needs more, so the command runs on its own thread.
const MAIN_STACK_BYTES: usize = 16 * 1024 * 1024;

fn main() {
    let worker = thread::Builder::new()
        .name("main".to_string())
        .stack_size(MAIN_STACK_BYTES)
        .spawn(run_command)
        .expect("failed to start the command thread");
    if worker.join().is_err() {
        // The panic message is already printed.
        process::exit(101);
    }
}

fn run_command() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0].starts_with('-') {
        let mut profile_name = mutonse::auth::DEFAULT_PROFILE_NAME.to_string();
        let mut force_permanent = false;
        let mut verbose = false;
        let mut token: Option<String> = None;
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
                    profile_name = name.clone();
                }
                "--permanent" => {
                    force_permanent = true;
                }
                "-v" | "--verbose" => {
                    verbose = true;
                }
                "--token" => {
                    i += 1;
                    token = args.get(i).cloned();
                }
                other => {
                    eprintln!("error: unknown option '{other}'");
                    print_usage();
                    process::exit(1);
                }
            }
            i += 1;
        }
        launch_profile_session(&profile_name, force_permanent, verbose, token.as_deref());
        return;
    }

    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            print_usage();
        }
        "ps" => {
            for id in mutonse::mesh::list_local_pipe_ids() {
                if let Some(profile) = mutonse::config::find_profile_by_engine_id(&id) {
                    println!("{id} (profile: {profile})");
                } else {
                    println!("{id}");
                }
            }
        }
        "profiles" => {
            let profiles = mutonse::auth::list_profiles();
            if profiles.is_empty() {
                println!(
                    "(no profiles yet; default profile will be created on first launch in {})",
                    mutonse::auth::profiles_dir().display()
                );
            } else {
                let running = mutonse::mesh::list_local_pipe_ids();
                for name in profiles {
                    match mutonse::config::RuntimeConfig::from_profile(&name) {
                        Ok(cfg) => {
                            let id = cfg.engine_id.as_deref().unwrap_or("-");
                            let state = if running.iter().any(|r| r == id) {
                                "running"
                            } else {
                                "stopped"
                            };
                            let perm = if cfg.permanent { "permanent" } else { "ephemeral" };
                            println!("  {name:<16} engine_id={id}  [{state}, {perm}]");
                        }
                        Err(err) => println!("  {name:<16} (invalid: {err})"),
                    }
                }
            }
        }
        "attach" => {
            let mut token: Option<String> = None;
            let mut target: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    other => {
                        target = Some(other.to_string());
                    }
                }
                i += 1;
            }
            let Some(target) = target else {
                eprintln!("error: missing engine ID or endpoint after 'attach'");
                eprintln!("Usage: muton_cli attach [--token <token>] <ID | pipe://... | http://host:port>");
                process::exit(1);
            };
            repl::run_remote_repl(&target, token.as_deref(), false);
        }
        "stop" => {
            let mut token: Option<String> = None;
            let mut stop_all = false;
            let mut profile_opt: Option<String> = None;
            let mut targets: Vec<String> = Vec::new();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    "--profile" => {
                        i += 1;
                        let Some(name) = args.get(i) else {
                            eprintln!("error: missing profile name after '--profile'");
                            process::exit(1);
                        };
                        profile_opt = Some(name.clone());
                    }
                    "--all" => {
                        stop_all = true;
                    }
                    other if other.starts_with('-') => {
                        eprintln!("error: unknown option '{other}' for stop");
                        process::exit(1);
                    }
                    other => {
                        targets.push(other.to_string());
                    }
                }
                i += 1;
            }
            if let Some(ref pname) = profile_opt {
                match mutonse::config::RuntimeConfig::from_profile(pname) {
                    Ok(cfg) => {
                        if let Some(id) = cfg.engine_id {
                            targets.push(id);
                        } else {
                            eprintln!("error: profile '{pname}' has no engine_id");
                            process::exit(1);
                        }
                    }
                    Err(err) => {
                        eprintln!("error: failed to load profile '{pname}': {err}");
                        process::exit(1);
                    }
                }
            }
            if stop_all {
                targets = mutonse::mesh::list_local_pipe_ids();
                if targets.is_empty() {
                    println!("no running local muton_se instances found");
                    return;
                }
            }
            if targets.is_empty() {
                // Default: stop the `default` profile engine if present.
                match mutonse::config::RuntimeConfig::from_profile(
                    mutonse::auth::DEFAULT_PROFILE_NAME,
                ) {
                    Ok(cfg) => {
                        if let Some(id) = cfg.engine_id {
                            targets.push(id);
                        }
                    }
                    Err(_) => {
                        println!("no default profile or running muton_se instance specified");
                        return;
                    }
                }
            }
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build tokio runtime");
            let mut failed = false;
            for target in &targets {
                let res = rt.block_on(async {
                    let mut client =
                        mutonse::mesh::RemoteClient::connect_with_token(target, token.as_deref())
                            .await?;
                    let engine_id = client.engine_id.clone();
                    let endpoint = client.endpoint.clone();
                    let msg = client.exec_command("shutdown").await?;
                    Ok::<(String, String, String), String>((engine_id, endpoint, msg))
                });
                match res {
                    Ok((engine_id, endpoint, msg)) => {
                        if !msg.is_empty() {
                            print!("{msg}");
                            if !msg.ends_with('\n') {
                                println!();
                            }
                        }
                        if mutonse::mesh::is_pipe_endpoint(&endpoint) {
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while Instant::now() < deadline {
                                if !mutonse::mesh::list_local_pipe_ids()
                                    .iter()
                                    .any(|id| id == &engine_id)
                                {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(50));
                            }
                        }
                        println!("stopped mutonse.{engine_id}");
                    }
                    Err(err) => {
                        eprintln!("failed to stop '{target}': {err}");
                        failed = true;
                    }
                }
            }
            if failed {
                process::exit(1);
            }
        }
        "logs" => {
            let mut token: Option<String> = None;
            let mut profile_opt: Option<String> = None;
            let mut target_opt: Option<String> = None;
            let mut limit: usize = 50;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    "--profile" => {
                        i += 1;
                        let Some(name) = args.get(i) else {
                            eprintln!("error: missing profile name after '--profile'");
                            process::exit(1);
                        };
                        profile_opt = Some(name.clone());
                    }
                    "-n" | "--lines" => {
                        i += 1;
                        let Some(v) = args.get(i) else {
                            eprintln!("error: missing count after '-n'");
                            process::exit(1);
                        };
                        match v.parse::<usize>() {
                            Ok(n) => limit = n,
                            Err(_) => {
                                eprintln!("error: invalid line count '{v}'");
                                process::exit(1);
                            }
                        }
                    }
                    other if other.starts_with('-') => {
                        eprintln!("error: unknown option '{other}' for logs");
                        process::exit(1);
                    }
                    other => {
                        target_opt = Some(other.to_string());
                    }
                }
                i += 1;
            }
            let target = if let Some(t) = target_opt {
                t
            } else {
                let pname = profile_opt
                    .as_deref()
                    .unwrap_or(mutonse::auth::DEFAULT_PROFILE_NAME);
                match mutonse::config::RuntimeConfig::from_profile(pname) {
                    Ok(cfg) => cfg.engine_id.unwrap_or_else(|| pname.to_string()),
                    Err(err) => {
                        eprintln!("error: failed to load profile '{pname}': {err}");
                        process::exit(1);
                    }
                }
            };
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build tokio runtime");
            let rpc_res = rt.block_on(async {
                let mut client =
                    mutonse::mesh::RemoteClient::connect_with_token(&target, token.as_deref())
                        .await?;
                client.exec_command(&format!("logs {limit}")).await
            });
            match rpc_res {
                Ok(output) => {
                    print!("{output}");
                    if !output.is_empty() && !output.ends_with('\n') {
                        println!();
                    }
                }
                Err(_) => {
                    // Fallback to local log file when the engine is stopped.
                    let log_path = mutonse::auth::default_log_file_path(&target);
                    match fs::read_to_string(&log_path) {
                        Ok(content) => {
                            let lines: Vec<&str> = content.lines().collect();
                            let skip = lines.len().saturating_sub(limit);
                            for line in &lines[skip..] {
                                println!("{line}");
                            }
                        }
                        Err(_) => {
                            eprintln!(
                                "no running muton_se or local log file found for '{target}' (checked {})",
                                log_path.display()
                            );
                            process::exit(1);
                        }
                    }
                }
            }
        }
        "repl" => {
            let mut profile_name: Option<String> = None;
            let mut mode_override: Option<mutonse::jit::ExecutionMode> = None;
            let mut engine_id_override: Option<String> = None;
            let mut listen_override: Option<String> = None;
            let mut attach_target: Option<String> = None;
            let mut token: Option<String> = None;
            let mut state_file_override: Option<String> = None;
            let mut state_dir_override: Option<String> = None;
            let mut no_state_override: Option<bool> = None;
            let mut history_limit_override: Option<usize> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--profile" => {
                        i += 1;
                        profile_name = args.get(i).cloned();
                    }
                    "--attach" => {
                        i += 1;
                        attach_target = args.get(i).cloned();
                    }
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    "--jit" => mode_override = Some(mutonse::jit::ExecutionMode::LlvmJit),
                    "--engine-id" => {
                        i += 1;
                        engine_id_override = args.get(i).cloned();
                    }
                    "--public" => {
                        if let Some(next) = args.get(i + 1) {
                            if !next.starts_with('-') {
                                i += 1;
                                listen_override = Some(next.clone());
                            } else {
                                listen_override = Some("127.0.0.1:0".to_string());
                            }
                        } else {
                            listen_override = Some("127.0.0.1:0".to_string());
                        }
                    }
                    "--listen" => {
                        i += 1;
                        listen_override = args.get(i).cloned();
                    }
                    "--state" => {
                        i += 1;
                        no_state_override = Some(false);
                        state_file_override = args.get(i).cloned();
                    }
                    "--state-dir" => {
                        i += 1;
                        no_state_override = Some(false);
                        state_dir_override = args.get(i).cloned();
                    }
                    "--history-limit" => {
                        i += 1;
                        let val = args.get(i).map(String::as_str).unwrap_or("");
                        match mutonse::config::parse_history_limit(val) {
                            Ok(n) => history_limit_override = Some(n),
                            Err(err) => {
                                eprintln!("error: {err}");
                                process::exit(1);
                            }
                        }
                    }
                    "--no-state" => {
                        no_state_override = Some(true);
                        state_file_override = None;
                    }
                    other => {
                        eprintln!("error: unknown option '{other}' for repl");
                        process::exit(1);
                    }
                }
                i += 1;
            }
            if attach_target.is_some() && history_limit_override.is_some() {
                eprintln!("error: '--history-limit' cannot be used with '--attach' (set it when starting the engine)");
                process::exit(1);
            }
            if let Some(target) = attach_target {
                repl::run_remote_repl(&target, token.as_deref(), false);
            } else {
                let mut cfg = if let Some(ref pname) = profile_name {
                    match mutonse::config::RuntimeConfig::load_or_create_profile(pname) {
                        Ok((c, _)) => c,
                        Err(err) => {
                            eprintln!("error: {err}");
                            process::exit(1);
                        }
                    }
                } else {
                    mutonse::config::RuntimeConfig::default()
                };
                if let Some(m) = mode_override {
                    cfg.mode = m;
                }
                if let Some(id) = engine_id_override {
                    cfg.engine_id = Some(id);
                }
                if let Some(l) = listen_override {
                    cfg.listen = Some(l);
                }
                if let Some(sf) = state_file_override {
                    cfg.state_file = Some(sf);
                }
                if let Some(sd) = state_dir_override {
                    cfg.state_dir = Some(sd);
                }
                if let Some(ns) = no_state_override {
                    cfg.no_state = ns;
                }
                if history_limit_override.is_some() {
                    cfg.history_limit = history_limit_override;
                }
                repl::run_repl(
                    cfg.engine_id,
                    cfg.listen,
                    cfg.mode,
                    cfg.state_file,
                    cfg.state_dir,
                    cfg.no_state,
                    cfg.history_limit,
                );
            }
        }
        "run" => {
            let mut profile_name: Option<String> = None;
            let mut mode_override: Option<mutonse::jit::ExecutionMode> = None;
            let mut engine_id_override: Option<String> = None;
            let mut attach_target: Option<String> = None;
            let mut token: Option<String> = None;
            let mut state_file_override: Option<String> = None;
            let mut state_dir_override: Option<String> = None;
            let mut no_state_override: Option<bool> = None;
            let mut oneshot = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--oneshot" => oneshot = true,
                    "--profile" => {
                        i += 1;
                        profile_name = args.get(i).cloned();
                    }
                    "--attach" => {
                        i += 1;
                        attach_target = args.get(i).cloned();
                    }
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    "--jit" => mode_override = Some(mutonse::jit::ExecutionMode::LlvmJit),
                    "--engine-id" => {
                        i += 1;
                        engine_id_override = args.get(i).cloned();
                    }
                    "--state" => {
                        i += 1;
                        no_state_override = Some(false);
                        state_file_override = args.get(i).cloned();
                    }
                    "--state-dir" => {
                        i += 1;
                        no_state_override = Some(false);
                        state_dir_override = args.get(i).cloned();
                    }
                    "--no-state" => {
                        no_state_override = Some(true);
                        state_file_override = None;
                    }
                    _ => break,
                }
                i += 1;
            }
            if let Some(target) = attach_target {
                let source = match args.get(i).map(String::as_str) {
                    Some("-e") => read_source(&args[i..]),
                    Some(path) => match fs::read(path) {
                        Ok(bytes) => match muton_lang::header::parse_header_bytes(&bytes) {
                            Ok((_, decoded)) => decoded,
                            Err(err) => {
                                eprintln!("error: {path}: {err}");
                                process::exit(1);
                            }
                        },
                        Err(err) => {
                            eprintln!("error: failed to read '{path}': {err}");
                            process::exit(1);
                        }
                    },
                    None => {
                        eprintln!("error: missing file path or '-e <source>'");
                        process::exit(1);
                    }
                };
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build tokio runtime");
                let res = rt.block_on(async {
                    let mut client =
                        mutonse::mesh::RemoteClient::connect_with_token(&target, token.as_deref())
                            .await?;
                    if oneshot {
                        client.exec_snippet_oneshot(&source).await
                    } else {
                        client.exec_snippet(&source, false).await
                    }
                });
                match res {
                    Ok(out) => {
                        print!("{}", out.stdout);
                        eprint!("{}", out.stderr);
                        if out.exit_code != 0 {
                            process::exit(out.exit_code);
                        }
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        process::exit(1);
                    }
                }
                return;
            }
            let mut cfg = if let Some(ref pname) = profile_name {
                match mutonse::config::RuntimeConfig::load_or_create_profile(pname) {
                    Ok((c, _)) => c,
                    Err(err) => {
                        eprintln!("error: {err}");
                        process::exit(1);
                    }
                }
            } else {
                mutonse::config::RuntimeConfig::default()
            };
            if let Some(m) = mode_override {
                cfg.mode = m;
            }
            if let Some(id) = engine_id_override {
                cfg.engine_id = Some(id);
            }
            if let Some(sf) = state_file_override {
                cfg.state_file = Some(sf);
            }
            if let Some(sd) = state_dir_override {
                cfg.state_dir = Some(sd);
            }
            if let Some(ns) = no_state_override {
                cfg.no_state = ns;
            }
            let engine = match cfg.engine_id {
                Some(ref id) => mutonse::Engine::with_mode(id.clone(), cfg.mode),
                None => mutonse::Engine::spawn_with_mode(cfg.mode),
            };
            for dir in &cfg.search_paths {
                engine.add_search_path(dir);
            }
            // ADR-019 / #13: emit stdout/stderr immediately without waiting for block completion
            engine.enable_live_stdio();
            let state_file = cfg.resolve_state_file(&engine.id);
            if let Some(ref sf) = state_file {
                if let Err(err) = engine.enable_state_file(sf) {
                    exit_on_restore_failure(sf, &err);
                }
            }
            let run_result = match args.get(i).map(String::as_str) {
                Some("-e") => {
                    let source = read_source(&args[i..]);
                    if oneshot {
                        engine.run_source_oneshot(&source)
                    } else {
                        engine.run_source(&source)
                    }
                }
                Some(path) => {
                    if oneshot {
                        engine.run_file_oneshot(path)
                    } else {
                        engine.run_file(path)
                    }
                }
                None => {
                    eprintln!("error: missing file path or '-e <source>'");
                    process::exit(1);
                }
            };
            match run_result {
                Ok(out) => {
                    for w in &out.warnings {
                        eprintln!("{w}");
                    }
                    if let Some(code) = out.exit_code.filter(|c| *c != 0) {
                        let saved = save_confirmed_state(&engine, state_file.as_deref());
                        process::exit(if saved { code as i32 } else { 1 });
                    }
                }
                Err(err) => {
                    eprintln!("{err}");
                    // The blocks that did commit stay committed (ADR-025).
                    save_confirmed_state(&engine, state_file.as_deref());
                    process::exit(1);
                }
            }
        }
        "parse" => {
            let source = read_source(&args[1..]);
            match muton_lang::parse(&source) {
                Ok(program) => println!("{program:#?}"),
                Err(err) => {
                    eprintln!("{err}");
                    process::exit(1);
                }
            }
        }
        "ir" => {
            let source = read_source(&args[1..]);
            match muton_lang::parse(&source) {
                Ok(mut program) => {
                    if let Err(err) =
                        muton_lang::alias::resolve_aliases_and_check_imports(&mut program)
                    {
                        eprintln!("{err}");
                        process::exit(1);
                    }
                    let ir = muton_lang::ir::lower_to_ir(&program, "local", "script");
                    print!("{ir}");
                }
                Err(err) => {
                    eprintln!("{err}");
                    process::exit(1);
                }
            }
        }
        "uml" => {
            let mut kind = UmlKind::Object;
            let mut format = UmlFormat::Mermaid;
            let mut rest: Vec<String> = Vec::new();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--kind" => {
                        i += 1;
                        kind = match args.get(i).map(String::as_str) {
                            Some("object") => UmlKind::Object,
                            Some("sequence") => UmlKind::Sequence,
                            Some("dag") => UmlKind::Dag,
                            other => {
                                eprintln!("error: invalid --kind '{other:?}' (expected object|sequence|dag)");
                                process::exit(1);
                            }
                        };
                    }
                    "--format" => {
                        i += 1;
                        format = match args.get(i).map(String::as_str) {
                            Some("mermaid") => UmlFormat::Mermaid,
                            Some("plantuml") => UmlFormat::PlantUml,
                            other => {
                                eprintln!("error: invalid --format '{other:?}' (expected mermaid|plantuml)");
                                process::exit(1);
                            }
                        };
                    }
                    _ => {
                        rest = args[i..].to_vec();
                        break;
                    }
                }
                i += 1;
            }
            let source = read_source(&rest);
            match muton_lang::parse(&source) {
                Ok(mut program) => {
                    if let Err(err) =
                        muton_lang::alias::resolve_aliases_and_check_imports(&mut program)
                    {
                        eprintln!("{err}");
                        process::exit(1);
                    }
                    let ir = muton_lang::ir::lower_to_ir(&program, "local", "script");
                    let diagram = muton_lang::uml::generate_uml(&ir, kind, format);
                    print!("{diagram}");
                }
                Err(err) => {
                    eprintln!("{err}");
                    process::exit(1);
                }
            }
        }
        other => {
            eprintln!("error: unknown subcommand '{other}'");
            print_usage();
            process::exit(1);
        }
    }
}

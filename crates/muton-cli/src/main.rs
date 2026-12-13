mod repl;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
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
    eprintln!("  muton_cli ps");
    eprintln!("  muton_cli attach [--token <token>] <ID | pipe://... | http://host:port>");
    eprintln!("  muton_cli stop   [--token <token>] <ID | pipe://... | http://host:port>... | --all");
    eprintln!("  muton_cli repl   [--attach <ID|url>] [--token <token>] [--jit] [--engine-id <id>] [--public [host:port]] [--listen <host:port>] [--state <file> | --state-dir <dir> | --no-state]");
    eprintln!("  muton_cli run    [--attach <ID|url>] [--token <token>] [--jit] [--engine-id <id>] [--state <file> | --state-dir <dir> | --no-state] <file | -e source>");
    eprintln!("  muton_cli parse  <file | -e source>");
    eprintln!("  muton_cli ir     <file | -e source>");
    eprintln!("  muton_cli uml    [--kind object|sequence|dag] [--format mermaid|plantuml] <file | -e source>");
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

fn resolve_muton_se_binary() -> PathBuf {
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
    PathBuf::from(bin_name)
}

fn spawn_muton_se_and_wait() -> Result<String, String> {
    let new_id = mutonse::Engine::spawn().id.clone();
    let bin = resolve_muton_se_binary();

    let mut cmd = Command::new(&bin);
    cmd.arg("--permanent")
        .arg("--engine-id")
        .arg(&new_id)
        .stdin(Stdio::null())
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
            "failed to launch '{}' (--permanent): {e}",
            bin.display()
        )
    })?;

    // Wait for `pipe://muton_se_<new_id>` to become visible
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if mutonse::mesh::list_local_pipe_ids()
            .iter()
            .any(|id| id == &new_id)
        {
            return Ok(new_id);
        }
        thread::sleep(Duration::from_millis(50));
    }

    Err(format!(
        "timed out waiting for muton_se '{new_id}' pipe to start"
    ))
}

fn interactive_default_attach() {
    let running = mutonse::mesh::list_local_pipe_ids();
    match running.len() {
        0 => {
            print!("No running muton_se instance found. Start a new muton_se and attach? [Y/n]: ");
            let _ = io::stdout().flush();
            let mut answer = String::new();
            if io::stdin().read_line(&mut answer).is_err() {
                return;
            }
            let ans = answer.trim().to_ascii_lowercase();
            if ans.is_empty() || ans == "y" || ans == "yes" {
                println!("Starting muton_se...");
                match spawn_muton_se_and_wait() {
                    Ok(id) => repl::run_remote_repl(&id, None),
                    Err(err) => {
                        eprintln!("error: {err}");
                        process::exit(1);
                    }
                }
            }
        }
        1 => {
            let target = &running[0];
            print!("Running muton_se instance found: '{target}'. Attach? [Y/n/new]: ");
            let _ = io::stdout().flush();
            let mut answer = String::new();
            if io::stdin().read_line(&mut answer).is_err() {
                return;
            }
            let ans = answer.trim().to_ascii_lowercase();
            if ans.is_empty() || ans == "y" || ans == "yes" {
                repl::run_remote_repl(target, None);
            } else if ans == "new" {
                println!("Starting muton_se...");
                match spawn_muton_se_and_wait() {
                    Ok(id) => repl::run_remote_repl(&id, None),
                    Err(err) => {
                        eprintln!("error: {err}");
                        process::exit(1);
                    }
                }
            }
        }
        _ => {
            println!("Running muton_se instances:");
            for (idx, id) in running.iter().enumerate() {
                println!("  {}) {id}", idx + 1);
            }
            println!("  n) Start a new muton_se instance");
            print!("Select instance [1]: ");
            let _ = io::stdout().flush();

            let mut choice = String::new();
            if io::stdin().read_line(&mut choice).is_err() {
                return;
            }
            let trimmed = choice.trim();
            if trimmed.eq_ignore_ascii_case("n") || trimmed.eq_ignore_ascii_case("new") {
                println!("Starting muton_se...");
                match spawn_muton_se_and_wait() {
                    Ok(id) => repl::run_remote_repl(&id, None),
                    Err(err) => {
                        eprintln!("error: {err}");
                        process::exit(1);
                    }
                }
            } else {
                let idx = if trimmed.is_empty() {
                    1usize
                } else {
                    match trimmed.parse::<usize>() {
                        Ok(n) if n >= 1 && n <= running.len() => n,
                        _ => {
                            eprintln!("error: invalid selection '{trimmed}'");
                            process::exit(1);
                        }
                    }
                };
                repl::run_remote_repl(&running[idx - 1], None);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        interactive_default_attach();
        return;
    }

    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            print_usage();
        }
        "ps" => {
            for id in mutonse::mesh::list_local_pipe_ids() {
                println!("{id}");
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
            repl::run_remote_repl(&target, token.as_deref());
        }
        "stop" => {
            let mut token: Option<String> = None;
            let mut stop_all = false;
            let mut targets: Vec<String> = Vec::new();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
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
            if stop_all {
                targets = mutonse::mesh::list_local_pipe_ids();
                if targets.is_empty() {
                    println!("no running local muton_se instances found");
                    return;
                }
            }
            if targets.is_empty() {
                eprintln!("error: missing engine ID/endpoint or '--all' after 'stop'");
                eprintln!("Usage: muton_cli stop [--token <token>] <ID | pipe://... | http://host:port>... | --all");
                process::exit(1);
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
        "repl" => {
            let mut mode = mutonse::jit::ExecutionMode::Interpreter;
            let mut engine_id: Option<String> = None;
            let mut listen_addr: Option<String> = None;
            let mut attach_target: Option<String> = None;
            let mut token: Option<String> = None;
            let mut state_file: Option<String> = None;
            let mut state_dir: Option<String> = None;
            let mut no_state = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--attach" => {
                        i += 1;
                        attach_target = args.get(i).cloned();
                    }
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    "--jit" => mode = mutonse::jit::ExecutionMode::LlvmJit,
                    "--engine-id" => {
                        i += 1;
                        engine_id = args.get(i).cloned();
                    }
                    "--public" => {
                        if let Some(next) = args.get(i + 1) {
                            if !next.starts_with('-') {
                                i += 1;
                                listen_addr = Some(next.clone());
                            } else {
                                listen_addr = Some("127.0.0.1:0".to_string());
                            }
                        } else {
                            listen_addr = Some("127.0.0.1:0".to_string());
                        }
                    }
                    "--listen" => {
                        i += 1;
                        listen_addr = args.get(i).cloned();
                    }
                    "--state" => {
                        i += 1;
                        no_state = false;
                        state_file = args.get(i).cloned();
                    }
                    "--state-dir" => {
                        i += 1;
                        no_state = false;
                        state_dir = args.get(i).cloned();
                    }
                    "--no-state" => {
                        no_state = true;
                        state_file = None;
                    }
                    other => {
                        eprintln!("error: unknown option '{other}' for repl");
                        process::exit(1);
                    }
                }
                i += 1;
            }
            if let Some(target) = attach_target {
                repl::run_remote_repl(&target, token.as_deref());
            } else {
                repl::run_repl(engine_id, listen_addr, mode, state_file, state_dir, no_state);
            }
        }
        "run" => {
            let mut mode = mutonse::jit::ExecutionMode::Interpreter;
            let mut engine_id: Option<String> = None;
            let mut attach_target: Option<String> = None;
            let mut token: Option<String> = None;
            let mut state_file: Option<String> = None;
            let mut state_dir: Option<String> = None;
            let mut no_state = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--attach" => {
                        i += 1;
                        attach_target = args.get(i).cloned();
                    }
                    "--token" => {
                        i += 1;
                        token = args.get(i).cloned();
                    }
                    "--jit" => mode = mutonse::jit::ExecutionMode::LlvmJit,
                    "--engine-id" => {
                        i += 1;
                        engine_id = args.get(i).cloned();
                    }
                    "--state" => {
                        i += 1;
                        no_state = false;
                        state_file = args.get(i).cloned();
                    }
                    "--state-dir" => {
                        i += 1;
                        no_state = false;
                        state_dir = args.get(i).cloned();
                    }
                    "--no-state" => {
                        no_state = true;
                        state_file = None;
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
                    client.exec_snippet(&source, false).await
                });
                match res {
                    Ok(out) => {
                        print!("{}", out.stdout);
                        eprint!("{}", out.stderr);
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        process::exit(1);
                    }
                }
                return;
            }
            let engine = match engine_id {
                Some(id) => mutonse::Engine::with_mode(id, mode),
                None => mutonse::Engine::spawn_with_mode(mode),
            };
            let state_cfg = mutonse::config::RuntimeConfig {
                state_file,
                state_dir,
                no_state,
                ..Default::default()
            };
            if let Some(ref sf) = state_cfg.resolve_state_file(&engine.id) {
                if let Err(err) = engine.enable_state_file(sf) {
                    eprintln!(
                        "warning: failed to restore state from '{}': {err}",
                        sf.display()
                    );
                }
            }
            let run_result = match args.get(i).map(String::as_str) {
                Some("-e") => {
                    let source = read_source(&args[i..]);
                    engine.run_source(&source)
                }
                Some(path) => engine.run_file(path),
                None => {
                    eprintln!("error: missing file path or '-e <source>'");
                    process::exit(1);
                }
            };
            match run_result {
                Ok(out) => {
                    print!("{}", out.stdout);
                    eprint!("{}", out.stderr);
                }
                Err(err) => {
                    eprintln!("{err}");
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
                Ok(program) => {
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
                Ok(program) => {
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

use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::sync::Arc;

use mutonse::jit::ExecutionMode;
use mutonse::Engine;

pub fn run_repl(
    engine_id: Option<String>,
    listen_addr: Option<String>,
    mode: ExecutionMode,
    state_file: Option<String>,
    state_dir: Option<String>,
    no_state: bool,
    history_limit: Option<usize>,
) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    let _enter = rt.enter();

    let engine = Arc::new(match engine_id {
        Some(id) => Engine::with_mode(id, mode),
        None => Engine::spawn_with_mode(mode),
    });

    let state_cfg = mutonse::config::RuntimeConfig {
        state_file,
        state_dir,
        no_state,
        history_limit,
        ..Default::default()
    };
    state_cfg.apply_history_limit(&engine);
    let resolved_state = state_cfg.resolve_state_file(&engine.id);

    let mut restored_info: Option<(usize, String)> = None;
    if let Some(ref sf) = resolved_state {
        match engine.enable_state_file(sf) {
            Ok(n) if n > 0 => restored_info = Some((n, sf.display().to_string())),
            Ok(_) => {}
            Err(err) => crate::exit_on_restore_failure(sf, &err),
        }
    }

    let mut is_public = false;
    let mut bound_endpoint: Option<String> = None;

    if let Some(addr_str) = listen_addr {
        match addr_str.parse::<SocketAddr>() {
            Ok(addr) => match rt.block_on(engine.serve_grpc(addr)) {
                Ok((bound, _handle)) => {
                    is_public = true;
                    bound_endpoint = Some(format!("http://{bound}"));
                }
                Err(err) => eprintln!("failed to start gRPC server: {err}"),
            },
            Err(err) => eprintln!("invalid listen address '{addr_str}': {err}"),
        }
    }

    let vis_desc = match &bound_endpoint {
        Some(ep) => format!("public ({ep})"),
        None => "private".to_string(),
    };
    let _ = is_public;

    println!(
        "muton v{} interactive engine (mutonse: {}, visibility: {vis_desc}, mode: {:?})",
        mutonse::ENGINE_VERSION,
        engine.id,
        engine.mode()
    );
    if let Some((n, path)) = restored_info {
        println!("restored {n} root object(s) from {path}");
    }

    println!("Type ':help' for commands, ':quit' to exit.");

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut lines = stdin.lock().lines();
    let mut buffer = String::new();

    loop {
        if buffer.is_empty() {
            print!("muton> ");
        } else {
            print!("  ...> ");
        }
        let _ = stdout.flush();

        let Some(Ok(line)) = lines.next() else {
            println!();
            break;
        };

        let trimmed = line.trim();

        // Allow `:cancel` to abort an in-progress multi-line input
        if !buffer.is_empty() && trimmed == ":cancel" {
            buffer.clear();
            println!("(input cancelled)");
            continue;
        }

        // Handle `mutonse:<message>` or shorthand `:<message>` when not inside a multi-line block
        if buffer.is_empty() {
            if let Some(msg) = parse_engine_message(trimmed) {
                if handle_command(msg, &engine, &rt) {
                    break;
                }
                continue;
            }
        }

        if buffer.is_empty() && trimmed.is_empty() {
            continue;
        }

        buffer.push_str(&line);
        buffer.push('\n');

        if !is_input_complete(&buffer) {
            continue;
        }

        let source = std::mem::take(&mut buffer);
        match engine.run_interactive(&source) {
            Ok(out) => {
                if !out.stdout.is_empty() {
                    print!("{}", out.stdout);
                    if !out.stdout.ends_with('\n') {
                        println!();
                    }
                }
                if !out.stderr.is_empty() {
                    eprint!("{}", out.stderr);
                    if !out.stderr.ends_with('\n') {
                        eprintln!();
                    }
                }
                if out.stdout.is_empty() && out.stderr.is_empty() {
                    if let Some((path, val)) = out.anonymous_result {
                        println!("=> {path} = {val}");
                    }
                }
                if let Some(code) = out.exit_code {
                    println!("(exit {code})");
                }
            }
            Err(err) => {
                eprintln!("{err}");
            }
        }
    }

    if let Err(err) = rt.block_on(engine.graceful_shutdown()) {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
    if let Some(ref sf) = resolved_state {
        println!("saved state to {}", sf.display());
    }
}

/// Attach to a running `muton_se` server over gRPC and run an interactive remote REPL.
/// When `auto_stop_on_exit` is `true` (engine was launched ephemerally by `muton_cli`),
/// `:quit` / EOF gracefully shuts down the attached `muton_se` before exiting.
pub fn run_remote_repl(target: &str, token: Option<&str>, auto_stop_on_exit: bool) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let mut client = match rt.block_on(mutonse::mesh::RemoteClient::connect_with_token(
        target, token,
    )) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    };

    println!(
        "muton_cli v{} attached to mutonse.{} ({}, server v{})",
        mutonse::ENGINE_VERSION,
        client.engine_id,
        client.endpoint,
        client.version
    );
    if auto_stop_on_exit {
        println!(
            "Type ':help' for commands, ':quit' to stop muton_se and exit, or ':detach' to leave it running."
        );
    } else {
        println!(
            "Type ':help' for commands, ':detach' or ':quit' to disconnect (muton_se stays running)."
        );
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut lines = stdin.lock().lines();
    let mut buffer = String::new();
    let mut keep_running = !auto_stop_on_exit;
    let mut already_shutdown = false;

    loop {
        if buffer.is_empty() {
            print!("muton[{}]> ", client.engine_id);
        } else {
            print!("  ...> ");
        }
        let _ = stdout.flush();

        let Some(Ok(line)) = lines.next() else {
            println!();
            break;
        };

        let trimmed = line.trim();

        if !buffer.is_empty() && trimmed == ":cancel" {
            buffer.clear();
            println!("(input cancelled)");
            continue;
        }

        if buffer.is_empty() {
            if let Some(msg) = parse_engine_message(trimmed) {
                let first = msg.split_whitespace().next().unwrap_or("");
                match first {
                    "detach" => {
                        keep_running = true;
                        println!("detached from mutonse.{}", client.engine_id);
                        break;
                    }
                    "quit" | "exit" | "q" => {
                        if keep_running {
                            println!("detached from mutonse.{}", client.engine_id);
                        }
                        break;
                    }
                    "help" | "h" => {
                        println!("Remote muton_se commands (executed over gRPC on mutonse.{}):", client.engine_id);
                        println!("  :id                            Show attached muton_se engine ID");
                        println!("  :ls [path] [-R|--depth N] [-l] List remote objects one level deep (alias :objects)");
                        println!("                                 -R/--depth: expand levels, -l: show full values");
                        println!("  :count [path]                  Count values under path on the remote engine");
                        println!("  :graph   | :history            Show remote Undo/Redo history nodes");
                        println!("  :undo / :redo / :commit        Undo, redo, or commit on remote muton_se");
                        println!("  :transact / :rollback          Transaction savepoint / rollback on remote muton_se");
                        println!("  :dispose <path>                Dispose a whole boundary on remote muton_se");
                        println!("  :save [file] / :load [file]    Save/load snapshot on remote muton_se");
                        println!("  :connect <url|id> / :disconnect <id>");
                        println!("  :peers / :services             List remote mesh peers and services");
                        println!("  :register / :unregister / :plugin / :wasm");
                        println!("  :ir                            Show Block IR of the last executed snippet");
                        println!("  :uml [object|sequence|dag] [mermaid|plantuml]");
                        println!("                                 Render UML of the engine/boundary");
                        println!("  :logs [N]                      Show recent engine event logs (default: 50)");
                        println!("  :cancel                        Cancel an in-progress multi-line input");
                        println!("  :detach                        Disconnect CLI (remote muton_se keeps running)");
                        if auto_stop_on_exit {
                            println!("  :quit    | :exit | :shutdown   Gracefully stop muton_se and exit CLI");
                        } else {
                            println!("  :quit    | :exit               Disconnect CLI (remote muton_se keeps running)");
                            println!("  :shutdown                      Gracefully stop remote muton_se and exit CLI");
                        }
                    }
                    "shutdown" => match rt.block_on(client.exec_command("shutdown")) {
                        Ok(output) => {
                            if !output.is_empty() {
                                print!("{output}");
                                if !output.ends_with('\n') {
                                    println!();
                                }
                            }
                            already_shutdown = true;
                            break;
                        }
                        Err(err) => eprintln!("{err}"),
                    },
                    _ => match rt.block_on(client.exec_command(msg)) {
                        Ok(output) => {
                            if !output.is_empty() {
                                print!("{output}");
                                if !output.ends_with('\n') {
                                    println!();
                                }
                            }
                        }
                        Err(err) => eprintln!("{err}"),
                    },
                }
                continue;
            }
        }

        if buffer.is_empty() && trimmed.is_empty() {
            continue;
        }

        buffer.push_str(&line);
        buffer.push('\n');

        if !is_input_complete(&buffer) {
            continue;
        }

        let source = std::mem::take(&mut buffer);
        match rt.block_on(client.exec_snippet(&source, true)) {
            Ok(out) => {
                if !out.stdout.is_empty() {
                    print!("{}", out.stdout);
                    if !out.stdout.ends_with('\n') {
                        println!();
                    }
                }
                if !out.stderr.is_empty() {
                    eprint!("{}", out.stderr);
                    if !out.stderr.ends_with('\n') {
                        eprintln!();
                    }
                }
                if out.stdout.is_empty() && out.stderr.is_empty() {
                    if let Some((path, val)) = out.anonymous_result {
                        println!("=> {path} = {val}");
                    }
                }
            }
            Err(err) => eprintln!("{err}"),
        }
    }

    if !keep_running && !already_shutdown {
        match rt.block_on(client.exec_command("shutdown")) {
            Ok(output) => {
                if !output.is_empty() {
                    print!("{output}");
                    if !output.ends_with('\n') {
                        println!();
                    }
                }
                if mutonse::mesh::is_pipe_endpoint(&client.endpoint) {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while std::time::Instant::now() < deadline {
                        if !mutonse::mesh::list_local_pipe_ids()
                            .iter()
                            .any(|id| id == &client.engine_id)
                        {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
                println!("stopped mutonse.{}", client.engine_id);
            }
            Err(err) => eprintln!("warning: failed to stop mutonse.{}: {err}", client.engine_id),
        }
    }
}

/// Parse `mutonse:<message>` or REPL shorthand `:<message>` (with optional trailing `;`).
fn parse_engine_message(trimmed: &str) -> Option<&str> {
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed).trim();
    if let Some(rest) = body.strip_prefix("mutonse:") {
        Some(rest.trim())
    } else if let Some(rest) = body.strip_prefix(':') {
        Some(rest.trim())
    } else {
        None
    }
}

/// Dispatch a message sent to `mutonse` (`mutonse:<msg>` / `:<msg>`).
/// Returns `true` if the REPL should exit.
fn handle_command(msg_line: &str, engine: &Arc<Engine>, rt: &tokio::runtime::Runtime) -> bool {
    let parts: Vec<&str> = msg_line.split_whitespace().collect();
    if parts.is_empty() {
        return false;
    }
    match parts[0] {
        "quit" | "exit" | "q" | "shutdown" => return true,
        "help" | "h" => {
            println!("mutonse messages (`:<msg>` is shorthand for `mutonse:<msg>`):");
            println!("  :id                            Show this mutonse script engine ID");
            println!("  :public [host:port]            Expose this mutonse via gRPC (default: 127.0.0.1:0)");
            println!("  :connect <mutonse.id | url>    Connect to another mutonse and mount mutonse.<id>.*");
            println!("  :disconnect <mutonse.id>       Disconnect from a connected mutonse peer");
            println!("  :plugin <namespace> <url>      Mount a third-party gRPC plugin under <namespace>");
            println!("  :register <service> <url>      Register a gRPC service in the network Service Mesh");
            println!("  :unregister <service>          Unregister a gRPC service from the Service Mesh");
            println!("  :wasm <namespace> <file.wasm>  Load a sandboxed Wasm plugin under <namespace>");
            println!("  :services                      List services known in the gRPC Service Mesh");
            println!("  :peers                         List connected mutonse peers");
            println!("  :ls [path] [-R|--depth N] [-l] List objects one level deep (alias :objects)");
            println!("                                 -R/--depth: expand levels, -l: show full values");
            println!("  :count [path]                  Count values under path (whole engine if omitted)");
            println!("  :graph   | :history            Show Object Graph Undo/Redo history nodes");
            println!("  :undo                          Undo one version in the Object Graph");
            println!("  :redo                          Redo one version in the Object Graph");
            println!("  :commit                        Commit current state and clear Undo buffer");
            println!("  :save [file]                   Serialize root object state to a snapshot file");
            println!("  :load [file]                   Restore root object state from a snapshot file");
            println!("  :transact                      Begin a transaction savepoint");
            println!("  :rollback                      Roll back to the latest transaction savepoint");
            println!("  :dispose <path>                Dispose a whole boundary (:undo restores it)");
            println!("  :ir                            Show Block IR of the last executed snippet");
            println!("  :uml [object|sequence|dag] [mermaid|plantuml]");
            println!("                                 Render UML of the engine/boundary");
            println!("  :logs [N]                      Show recent engine event logs (default: 50)");
            println!("  :cancel                        Cancel an in-progress multi-line input");
            println!("  :quit    | :exit | :shutdown   Gracefully save state and exit REPL");
        }
        "public" | "listen" => {
            let addr_str = parts.get(1).copied().unwrap_or("127.0.0.1:0");
            match addr_str.parse::<SocketAddr>() {
                Ok(addr) => match rt.block_on(engine.serve_grpc(addr)) {
                    Ok((bound, _handle)) => {
                        println!("mutonse.{} is now public on http://{bound}", engine.id)
                    }
                    Err(err) => eprintln!("{err}"),
                },
                Err(err) => eprintln!("invalid address '{addr_str}': {err}"),
            }
        }
        _ => match rt.block_on(engine.execute_admin_command(msg_line)) {
            Ok(output) => {
                if !output.is_empty() {
                    print!("{output}");
                    if !output.ends_with('\n') {
                        println!();
                    }
                }
            }
            Err(err) => eprintln!("{err}"),
        },
    }
    false
}

/// Returns `true` when all delimiters (`{}`, `()`, `[]`) are balanced and the
/// input terminates with `;` or a block-closing `}` (ignoring strings and comments).
fn is_input_complete(src: &str) -> bool {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut brace_depth: isize = 0;
    let mut paren_depth: isize = 0;
    let mut bracket_depth: isize = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut last_sig: Option<char> = None;

    while i < bytes.len() {
        let rest = &src[i..];
        let ch = rest.chars().next().unwrap();

        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
                last_sig = Some('"');
            }
            i += ch.len_utf8();
            continue;
        }

        // Skip comments
        if rest.starts_with("//") {
            if let Some(nl) = rest.find('\n') {
                i += nl + 1;
            } else {
                break;
            }
            continue;
        }
        if rest.starts_with("/*") {
            if let Some(end) = rest[2..].find("*/") {
                i += 2 + end + 2;
                continue;
            } else {
                return false;
            }
        }

        match ch {
            '"' => in_string = true,
            '{' => {
                brace_depth += 1;
                last_sig = Some('{');
            }
            '}' => {
                brace_depth -= 1;
                last_sig = Some('}');
            }
            '(' => {
                paren_depth += 1;
                last_sig = Some('(');
            }
            ')' => {
                paren_depth -= 1;
                last_sig = Some(')');
            }
            '[' => {
                bracket_depth += 1;
                last_sig = Some('[');
            }
            ']' => {
                bracket_depth -= 1;
                last_sig = Some(']');
            }
            c if !c.is_whitespace() => {
                last_sig = Some(c);
            }
            _ => {}
        }

        i += ch.len_utf8();
    }

    !in_string
        && brace_depth <= 0
        && paren_depth <= 0
        && bracket_depth <= 0
        && matches!(last_sig, Some(';') | Some('}'))
}

#[cfg(test)]
mod tests {
    use super::{is_input_complete, parse_engine_message};

    #[test]
    fn engine_message_parsing() {
        assert_eq!(parse_engine_message(":ls"), Some("ls"));
        assert_eq!(parse_engine_message("mutonse:ls"), Some("ls"));
        assert_eq!(parse_engine_message("mutonse:ls;"), Some("ls"));
        assert_eq!(
            parse_engine_message("mutonse:connect mutonse.e_1234;"),
            Some("connect mutonse.e_1234")
        );
        assert_eq!(parse_engine_message("var x = 1;"), None);
    }

    #[test]
    fn repl_completeness_rules() {
        assert!(!is_input_complete("1 + 1\n"));
        assert!(is_input_complete("1 + 1;\n"));
        assert!(!is_input_complete("var x = 1\n+ 2\n"));
        assert!(is_input_complete("var x = 1\n+ 2;\n"));
        assert!(!is_input_complete("while (x < 10)\n"));
        assert!(!is_input_complete("while (x < 10) {\n x += 1;\n"));
        assert!(is_input_complete("while (x < 10) {\n x += 1;\n}\n"));
        assert!(!is_input_complete("/* unclosed"));
    }
}

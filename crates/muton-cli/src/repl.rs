use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::sync::Arc;

use muton_lang::ir::IrProgram;
use muton_lang::uml::{generate_uml, UmlFormat, UmlKind};
use mutonse::jit::ExecutionMode;
use mutonse::Engine;

pub fn run_repl(
    engine_id: Option<String>,
    listen_addr: Option<String>,
    mode: ExecutionMode,
    state_file: Option<String>,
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
    let mut last_ir: Option<IrProgram> = None;

    let mut restored_info: Option<(usize, String)> = None;
    if let Some(ref sf) = state_file {
        match engine.enable_state_file(sf) {
            Ok(n) if n > 0 => restored_info = Some((n, sf.clone())),
            Ok(_) => {}
            Err(err) => eprintln!("warning: failed to restore state from '{sf}': {err}"),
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
                if handle_command(msg, &engine, &rt, last_ir.as_ref()) {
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
                last_ir = Some(out.ir);
            }
            Err(err) => {
                eprintln!("{err}");
            }
        }
    }

    if let Some(ref sf) = state_file {
        match engine.save_state(sf) {
            Ok(n) => println!("saved {n} root object(s) to {sf}"),
            Err(err) => eprintln!("warning: failed to save state to '{sf}': {err}"),
        }
    }
}

/// Attach to a running `muton_se` server over gRPC and run an interactive remote REPL.
pub fn run_remote_repl(target: &str) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let mut client = match rt.block_on(mutonse::mesh::RemoteClient::connect(target)) {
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
    println!("Type ':help' for commands, ':detach' or ':quit' to disconnect (muton_se stays running).");

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut lines = stdin.lock().lines();
    let mut buffer = String::new();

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
                    "detach" | "quit" | "exit" | "q" => {
                        println!("detached from mutonse.{}", client.engine_id);
                        break;
                    }
                    "help" | "h" => {
                        println!("Remote muton_se commands (executed over gRPC on mutonse.{}):", client.engine_id);
                        println!("  :id                            Show attached muton_se engine ID");
                        println!("  :objects | :ls                 Show all objects on the remote Object Graph");
                        println!("  :graph   | :history            Show remote Undo/Redo history nodes");
                        println!("  :undo / :redo / :commit        Undo, redo, or commit on remote muton_se");
                        println!("  :transact / :rollback          Transaction savepoint / rollback on remote muton_se");
                        println!("  :save [file] / :load [file]    Save/load snapshot on remote muton_se");
                        println!("  :connect <url|id> / :disconnect <id>");
                        println!("  :peers / :services             List remote mesh peers and services");
                        println!("  :register / :unregister / :plugin / :wasm");
                        println!("  :cancel                        Cancel an in-progress multi-line input");
                        println!("  :detach  | :quit               Disconnect CLI (remote muton_se keeps running)");
                    }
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
fn handle_command(
    msg_line: &str,
    engine: &Arc<Engine>,
    rt: &tokio::runtime::Runtime,
    last_ir: Option<&IrProgram>,
) -> bool {
    let parts: Vec<&str> = msg_line.split_whitespace().collect();
    if parts.is_empty() {
        return false;
    }
    match parts[0] {
        "quit" | "exit" | "q" => return true,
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
            println!("  :objects | :ls                 Show all objects in the current Object Graph");
            println!("  :graph   | :history            Show Object Graph Undo/Redo history nodes");
            println!("  :undo                          Undo one version in the Object Graph");
            println!("  :redo                          Redo one version in the Object Graph");
            println!("  :commit                        Commit current state and clear Undo buffer");
            println!("  :save [file]                   Serialize root object state to a snapshot file");
            println!("  :load [file]                   Restore root object state from a snapshot file");
            println!("  :transact                      Begin a transaction savepoint");
            println!("  :rollback                      Roll back to the latest transaction savepoint");
            println!("  :ir                            Show Block IR of the last executed snippet");
            println!("  :uml [object|sequence|dag] [mermaid|plantuml]");
            println!("                                 Render UML of the last executed snippet");
            println!("  :cancel                        Cancel an in-progress multi-line input");
            println!("  :quit    | :exit               Exit REPL");
        }
        "id" => {
            println!("{}", engine.id);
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
        "connect" => {
            let Some(endpoint) = parts.get(1) else {
                eprintln!("usage: :connect <mutonse.id | http://host:port>");
                return false;
            };
            match rt.block_on(engine.connect_peer(*endpoint)) {
                Ok(peer) => println!(
                    "connected to mutonse.{} ({})",
                    peer.engine_id, peer.endpoint
                ),
                Err(err) => eprintln!("{err}"),
            }
        }
        "disconnect" => {
            let Some(target) = parts.get(1) else {
                eprintln!("usage: :disconnect <mutonse.id>");
                return false;
            };
            if engine.disconnect_peer(*target) {
                println!("disconnected from {target}");
            } else {
                eprintln!("peer '{target}' is not connected");
            }
        }
        "plugin" => {
            let (Some(ns), Some(endpoint)) = (parts.get(1), parts.get(2)) else {
                eprintln!("usage: :plugin <namespace> <http://host:port>");
                return false;
            };
            engine.mount_plugin(*ns, *endpoint);
            println!("mounted gRPC plugin '{ns}' -> {endpoint}");
        }
        "register" => {
            let (Some(name), Some(endpoint)) = (parts.get(1), parts.get(2)) else {
                eprintln!("usage: :register <service_name> <http://host:port>");
                return false;
            };
            engine.register_mesh_service(*name, *endpoint);
            println!("registered mesh service '{name}' -> {endpoint} (broadcasted to connected peers)");
        }
        "unregister" => {
            let Some(name) = parts.get(1) else {
                eprintln!("usage: :unregister <service_name>");
                return false;
            };
            if engine.unregister_mesh_service(*name) {
                println!("unregistered mesh service '{name}' (broadcasted to connected peers)");
            } else {
                eprintln!("service '{name}' was not found in Service Mesh");
            }
        }
        "wasm" => {
            let (Some(ns), Some(path)) = (parts.get(1), parts.get(2)) else {
                eprintln!("usage: :wasm <namespace> <path/to/plugin.wasm>");
                return false;
            };
            match engine.load_wasm_file(*ns, path) {
                Ok(()) => println!("loaded Wasm plugin '{ns}' from {path}"),
                Err(err) => eprintln!("{err}"),
            }
        }
        "services" => {
            let services = engine.known_services();
            if services.is_empty() {
                println!("(no services registered in Service Mesh)");
            } else {
                for svc in services {
                    if svc.owner_engine_id.is_empty() {
                        println!("  {} -> {}", svc.service_name, svc.endpoint);
                    } else {
                        println!(
                            "  {} -> {} (owner: mutonse.{})",
                            svc.service_name, svc.endpoint, svc.owner_engine_id
                        );
                    }
                }
            }
        }
        "peers" => {
            let peers = engine.peers();
            if peers.is_empty() {
                println!("(no connected peers)");
            } else {
                for p in peers {
                    println!("  mutonse.{} -> {}", p.engine_id, p.endpoint);
                }
            }
        }
        "objects" | "ls" => {
            let snap = engine.snapshot();
            if snap.is_empty() {
                println!("(no objects)");
            } else {
                for (path, val) in snap {
                    match engine.visibility(&path) {
                        muton_lang::ast::Visibility::Public => {
                            println!("  [public] {path} = {val}")
                        }
                        muton_lang::ast::Visibility::Protected => {
                            println!("  [protected] {path} = {val}")
                        }
                        muton_lang::ast::Visibility::Private => println!("  {path} = {val}"),
                    }
                }
            }
        }
        "graph" | "history" => {
            for (id, label, is_cur) in engine.history_summary() {
                let marker = if is_cur { "*" } else { " " };
                println!(" {marker} #{id} {label}");
            }
        }
        "undo" => {
            if engine.undo() {
                println!("undone (history nodes: {})", engine.history_len());
            } else {
                println!("nothing to undo");
            }
        }
        "redo" => {
            if engine.redo() {
                println!("redone (history nodes: {})", engine.history_len());
            } else {
                println!("nothing to redo");
            }
        }
        "commit" => {
            engine.commit();
            println!("committed (Undo buffer cleared)");
        }
        "save" => {
            let target = parts
                .get(1)
                .map(|s| std::path::PathBuf::from(*s))
                .or_else(|| engine.state_file_path())
                .unwrap_or_else(|| std::path::PathBuf::from(mutonse::DEFAULT_STATE_FILE));
            match engine.save_state(&target) {
                Ok(n) => println!("saved {n} root object(s) to {}", target.display()),
                Err(err) => eprintln!("{err}"),
            }
        }
        "load" => {
            let target = parts
                .get(1)
                .map(|s| std::path::PathBuf::from(*s))
                .or_else(|| engine.state_file_path())
                .unwrap_or_else(|| std::path::PathBuf::from(mutonse::DEFAULT_STATE_FILE));
            match engine.load_state(&target) {
                Ok(n) => println!("restored {n} root object(s) from {}", target.display()),
                Err(err) => eprintln!("{err}"),
            }
        }
        "transact" => {
            let depth = engine.begin_transaction();
            println!("transaction started (depth: {depth})");
        }
        "rollback" => {
            if engine.rollback_transaction() {
                println!("rolled back to transaction savepoint");
            } else {
                println!("no active transaction");
            }
        }
        "ir" => match last_ir {
            Some(ir) => print!("{ir}"),
            None => println!("(no IR yet)"),
        },
        "uml" => match last_ir {
            Some(ir) => {
                let kind = match parts.get(1).copied() {
                    None | Some("object") => UmlKind::Object,
                    Some("sequence") => UmlKind::Sequence,
                    Some("dag") => UmlKind::Dag,
                    Some(other) => {
                        eprintln!("unknown UML kind '{other}' (expected object|sequence|dag)");
                        return false;
                    }
                };
                let format = match parts.get(2).copied() {
                    None | Some("mermaid") => UmlFormat::Mermaid,
                    Some("plantuml") => UmlFormat::PlantUml,
                    Some(other) => {
                        eprintln!("unknown UML format '{other}' (expected mermaid|plantuml)");
                        return false;
                    }
                };
                print!("{}", generate_uml(ir, kind, format));
            }
            None => println!("(no IR yet)"),
        },
        other => {
            eprintln!("unknown mutonse message '{other}' (type ':help' for messages)");
        }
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
        if rest.starts_with("/--") {
            if let Some(end) = rest[3..].find("--/") {
                i += 3 + end + 3;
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

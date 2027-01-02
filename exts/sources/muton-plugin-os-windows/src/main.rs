mod com;
mod winapi;

use std::env;

use mutonse::mesh::{proto_to_value, value_to_proto};
use mutonse::pb;
use mutonse::pb::muton_plugin_server::MutonPlugin;
use mutonse::value::Value;
use tonic::{Request, Response, Status};

const DEFAULT_LISTEN: &str = "pipe://muton_plugin_os_windows";
const DEFAULT_SERVICE: &str = "ext.os.windows";

const SUPPORTED_SELECTORS: &[&str] = &[
    "selectors",
    "sysinfo",
    "processes",
    "kill",
    "exec",
    "powershell",
    "open",
    "reg_get",
    "reg_set",
    "reg_delete",
    "services",
    "service_status",
    "service_start",
    "service_stop",
    "com_create",
    "com_get",
    "com_set",
    "com_call",
    "com_release",
    "com_list",
    "wmi_query",
];

struct WindowsOsPluginService;

#[tonic::async_trait]
impl MutonPlugin for WindowsOsPluginService {
    async fn call_message(
        &self,
        request: Request<pb::CallMessageRequest>,
    ) -> Result<Response<pb::CallMessageResponse>, Status> {
        let req = request.into_inner();
        let selector = req.selector;
        let args: Vec<Value> = req.args.iter().map(proto_to_value).collect::<Result<_, _>>().map_err(Status::invalid_argument)?;

        let result = tokio::task::spawn_blocking(move || dispatch(&selector, &args))
            .await
            .map_err(|e| Status::internal(format!("plugin worker panicked: {e}")))?;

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

fn dispatch(selector: &str, args: &[Value]) -> Result<Value, String> {
    match selector {
        "selectors" => Ok(Value::array(
            SUPPORTED_SELECTORS
                .iter()
                .map(|s| Value::str(*s))
                .collect(),
        )),
        "sysinfo" => winapi::sysinfo(),
        "processes" => {
            let filter = opt_str("ext.os.windows:processes", args, 0)?;
            winapi::processes(filter)
        }
        "kill" => {
            let pid = expect_u32("ext.os.windows:kill", args, 0)?;
            winapi::kill_process(pid)
        }
        "exec" => {
            let program = expect_str("ext.os.windows:exec", args, 0)?;
            let cmd_args = extract_exec_args(args)?;
            winapi::handle_exec(program, &cmd_args)
        }
        "powershell" => {
            let script = expect_str("ext.os.windows:powershell", args, 0)?;
            winapi::handle_powershell(script)
        }
        "open" => {
            let target = expect_str("ext.os.windows:open", args, 0)?;
            let params = opt_str("ext.os.windows:open", args, 1)?;
            winapi::open_shell(target, params)
        }
        "reg_get" => {
            let key_path = expect_str("ext.os.windows:reg_get", args, 0)?;
            let value_name = expect_str("ext.os.windows:reg_get", args, 1)?;
            winapi::reg_get(key_path, value_name)
        }
        "reg_set" => {
            let key_path = expect_str("ext.os.windows:reg_set", args, 0)?;
            let value_name = expect_str("ext.os.windows:reg_set", args, 1)?;
            let value = args
                .get(2)
                .ok_or_else(|| "ext.os.windows:reg_set: missing argument 3 (value)".to_string())?;
            winapi::reg_set(key_path, value_name, value)
        }
        "reg_delete" => {
            let key_path = expect_str("ext.os.windows:reg_delete", args, 0)?;
            let value_name = expect_str("ext.os.windows:reg_delete", args, 1)?;
            winapi::reg_delete(key_path, value_name)
        }
        "services" => {
            let filter = opt_str("ext.os.windows:services", args, 0)?;
            winapi::services(filter)
        }
        "service_status" => {
            let name = expect_str("ext.os.windows:service_status", args, 0)?;
            winapi::service_status(name)
        }
        "service_start" => {
            let name = expect_str("ext.os.windows:service_start", args, 0)?;
            winapi::service_start(name)
        }
        "service_stop" => {
            let name = expect_str("ext.os.windows:service_stop", args, 0)?;
            winapi::service_stop(name)
        }
        "com_create" => {
            let prog_id = expect_str("ext.os.windows:com_create", args, 0)?;
            com::com_create(prog_id)
        }
        "com_get" => {
            let handle_id = com::parse_handle_id("ext.os.windows:com_get", args.first(), 0)?;
            let prop = expect_str("ext.os.windows:com_get", args, 1)?;
            com::com_get(handle_id, prop)
        }
        "com_set" => {
            let handle_id = com::parse_handle_id("ext.os.windows:com_set", args.first(), 0)?;
            let prop = expect_str("ext.os.windows:com_set", args, 1)?;
            let value = args
                .get(2)
                .cloned()
                .ok_or_else(|| "ext.os.windows:com_set: missing argument 3 (value)".to_string())?;
            com::com_set(handle_id, prop, value)
        }
        "com_call" => {
            let handle_id = com::parse_handle_id("ext.os.windows:com_call", args.first(), 0)?;
            let method = expect_str("ext.os.windows:com_call", args, 1)?;
            let call_args = if args.len() > 2 {
                args[2..].to_vec()
            } else {
                Vec::new()
            };
            com::com_call(handle_id, method, call_args)
        }
        "com_release" => {
            let handle_id = com::parse_handle_id("ext.os.windows:com_release", args.first(), 0)?;
            com::com_release(handle_id)
        }
        "com_list" => com::com_list(),
        "wmi_query" => {
            let wql = expect_str("ext.os.windows:wmi_query", args, 0)?;
            let namespace = opt_str("ext.os.windows:wmi_query", args, 1)?;
            com::wmi_query(wql, namespace)
        }
        other => Err(format!(
            "muton-plugin-os-windows: unknown selector ':{other}' (supported: {})",
            SUPPORTED_SELECTORS
                .iter()
                .map(|s| format!(":{s}"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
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

fn opt_str<'a>(fn_name: &str, args: &'a [Value], idx: usize) -> Result<Option<&'a str>, String> {
    match args.get(idx) {
        None | Some(Value::Void) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(format!(
            "{fn_name}: argument {} must be string or null, got {other:?}",
            idx + 1
        )),
    }
}

fn expect_u32(fn_name: &str, args: &[Value], idx: usize) -> Result<u32, String> {
    match args.get(idx) {
        Some(Value::Int(n)) if *n >= 0 && *n <= u32::MAX as i64 => Ok(*n as u32),
        Some(other) => Err(format!(
            "{fn_name}: argument {} must be non-negative integer, got {other:?}",
            idx + 1
        )),
        None => Err(format!("{fn_name}: missing argument {}", idx + 1)),
    }
}

fn extract_exec_args(args: &[Value]) -> Result<Vec<String>, String> {
    match args.get(1) {
        None | Some(Value::Void) => Ok(Vec::new()),
        Some(Value::Array(items)) if args.len() == 2 => {
            Ok(items.iter().map(|v| v.to_string()).collect())
        }
        Some(_) => Ok(args[1..].iter().map(|v| v.to_string()).collect()),
    }
}

fn print_usage() {
    println!("Usage: muton-plugin-os-windows [OPTIONS]");
    println!("  --listen <ENDPOINT>   Listen endpoint (default: {DEFAULT_LISTEN})");
    println!("                        Supports pipe://..., \\\\.\\pipe\\..., or host:port");
    println!("  --service <NAME>      Service Mesh name (default: {DEFAULT_SERVICE})");
    println!("  -h, --help            Show this help message");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut service_name = DEFAULT_SERVICE.to_string();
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
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => {
                eprintln!("unknown argument: {other}");
                print_usage();
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (endpoint, handle) =
        mutonse::mesh::serve_plugin_endpoint(WindowsOsPluginService, &listen, shutdown_rx)
            .await
            .map_err(|e| format!("failed to start muton-plugin-os-windows on '{listen}': {e}"))?;

    mutonse::mesh::register_service(&service_name, &endpoint);

    println!("muton-plugin-os-windows registered in Service Mesh as '{service_name}' ({endpoint})");
    println!("Use directly in muton script or REPL with:");
    println!("  import {service_name};");
    println!("  {service_name}:sysinfo() >> stdout;");

    tokio::signal::ctrl_c().await?;
    let _ = shutdown_tx.send(true);
    let _ = handle.await;
    mutonse::mesh::unregister_service(&service_name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_pipe_endpoint() -> String {
        let pid = std::process::id();
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("pipe://muton_test_os_windows_{pid}_{n}")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pipe_grpc_serves_selectors_and_unknown_error() {
        let pipe = unique_pipe_endpoint();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let (endpoint, handle) =
            mutonse::mesh::serve_plugin_endpoint(WindowsOsPluginService, &pipe, rx)
                .await
                .unwrap();

        let engine = Arc::new(mutonse::Engine::spawn());
        engine.mount_plugin("ext.os.windows", endpoint);

        let out = engine
            .run_source("ext.os.windows:selectors() >> stdout;")
            .unwrap();
        assert!(out.stdout.contains("sysinfo"));
        assert!(out.stdout.contains("reg_get"));
        assert!(out.stdout.contains("service_status"));

        let err = engine.run_source("ext.os.windows:nonexistent();");
        assert!(err.is_err());
        assert!(err
            .unwrap_err()
            .to_string()
            .contains("unknown selector ':nonexistent'"));

        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pipe_grpc_windows_sysinfo_processes_services_and_exec() {
        let pipe = unique_pipe_endpoint();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let (endpoint, handle) =
            mutonse::mesh::serve_plugin_endpoint(WindowsOsPluginService, &pipe, rx)
                .await
                .unwrap();

        let engine = Arc::new(mutonse::Engine::spawn());
        engine.mount_plugin("ext.os.windows", endpoint);

        // sysinfo
        let out = engine
            .run_source("ext.os.windows:sysinfo() >> stdout;")
            .unwrap();
        assert!(out.stdout.contains("computer_name"));
        assert!(out.stdout.contains("cpu_count"));

        // processes
        let out = engine
            .run_source("ext.os.windows:processes() >> stdout;")
            .unwrap();
        assert!(out.stdout.contains("\"pid\":"));

        // reg_get (read-only HKLM CurrentVersion)
        let out = engine
            .run_source(
                r#"ext.os.windows:reg_get("HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", "ProductName") >> stdout;"#,
            )
            .unwrap();
        assert!(out.stdout.contains("Windows"));

        // exec
        let out = engine
            .run_source(r#"ext.os.windows:exec("cmd.exe", "/C", "echo", "muton_ok") >> stdout;"#)
            .unwrap();
        assert!(out.stdout.contains("muton_ok"));

        // services & service_status
        let out = engine
            .run_source("ext.os.windows:services() >> stdout;")
            .unwrap();
        assert!(out.stdout.contains("\"state\":"));

        let out = engine
            .run_source(r#"ext.os.windows:service_status("RpcSs") >> stdout;"#)
            .unwrap();
        assert_eq!(out.stdout.trim(), "running");

        // powershell
        let out = engine
            .run_source(r#"ext.os.windows:powershell("Write-Output 'ps_ok'") >> stdout;"#)
            .unwrap();
        assert!(out.stdout.contains("ps_ok"));

        // reg_set -> reg_get -> reg_delete roundtrip under HKCU\Environment-safe temp subkey
        let test_key = format!(r"HKCU\Software\muton_plugin_os_windows_test_{}", std::process::id());
        let escaped_key = test_key.replace('\\', "\\\\");
        engine
            .run_source(&format!(
                r#"ext.os.windows:reg_set("{escaped_key}", "TestStr", "hello_muton");"#
            ))
            .unwrap();
        let out = engine
            .run_source(&format!(
                r#"ext.os.windows:reg_get("{escaped_key}", "TestStr") >> stdout;"#
            ))
            .unwrap();
        assert_eq!(out.stdout.trim(), "hello_muton");

        engine
            .run_source(&format!(
                r#"ext.os.windows:reg_set("{escaped_key}", "TestInt", 42);"#
            ))
            .unwrap();
        let out = engine
            .run_source(&format!(
                r#"ext.os.windows:reg_get("{escaped_key}", "TestInt") >> stdout;"#
            ))
            .unwrap();
        assert_eq!(out.stdout.trim(), "42");

        engine
            .run_source(&format!(
                r#"ext.os.windows:reg_delete("{escaped_key}", "TestStr");"#
            ))
            .unwrap();
        engine
            .run_source(&format!(
                r#"ext.os.windows:reg_delete("{escaped_key}", "TestInt");"#
            ))
            .unwrap();
        assert!(engine
            .run_source(&format!(
                r#"ext.os.windows:reg_get("{escaped_key}", "TestStr");"#
            ))
            .is_err());

        // Clean up temporary test registry key
        let _ = std::process::Command::new("reg.exe")
            .args(["delete", &test_key, "/f"])
            .output();

        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pipe_grpc_windows_com_and_wmi() {
        let pipe = unique_pipe_endpoint();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let (endpoint, handle) =
            mutonse::mesh::serve_plugin_endpoint(WindowsOsPluginService, &pipe, rx)
                .await
                .unwrap();

        let engine = Arc::new(mutonse::Engine::spawn());
        engine.mount_plugin("ext.os.windows", endpoint);

        // COM: WScript.Shell create -> call -> get -> list -> release
        let out = engine
            .run_source(
                r#"
                var sh = ext.os.windows:com_create("WScript.Shell");
                ext.os.windows:com_call(sh, "ExpandEnvironmentStrings", "%OS%") >> stdout;
                ext.os.windows:com_get(sh, "CurrentDirectory") >> stdout;
                ext.os.windows:com_list() >> stdout;
                ext.os.windows:com_release(sh) >> stdout;
                "#,
            )
            .unwrap();
        assert!(out.stdout.contains("Windows_NT"));
        assert!(out.stdout.contains("WScript.Shell"));
        assert!(out.stdout.contains("true"));

        // COM: Scripting.Dictionary set / add / count / item / release
        let out = engine
            .run_source(
                r#"
                var d = ext.os.windows:com_create("Scripting.Dictionary");
                ext.os.windows:com_set(d, "CompareMode", 1);
                ext.os.windows:com_get(d, "CompareMode") >> stdout;
                ext.os.windows:com_call(d, "Add", "lang", "muton");
                ext.os.windows:com_get(d, "Count") >> stdout;
                ext.os.windows:com_call(d, "Item", "lang") >> stdout;
                ext.os.windows:com_release(d);
                "#,
            )
            .unwrap();
        assert!(out.stdout.contains("1"));
        assert!(out.stdout.contains("muton"));

        // Releasing an unknown handle returns an error
        assert!(engine
            .run_source(r#"ext.os.windows:com_release("com:999999");"#)
            .is_err());

        // WMI: query Win32_OperatingSystem
        let out = engine
            .run_source(
                r#"ext.os.windows:wmi_query("SELECT Caption, Version FROM Win32_OperatingSystem") >> stdout;"#,
            )
            .unwrap();
        assert!(out.stdout.contains("\"Caption\":"));
        assert!(out.stdout.contains("Windows"));

        let _ = tx.send(true);
        let _ = handle.await;
    }
}

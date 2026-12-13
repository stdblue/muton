use std::process::Command;

use mutonse::value::Value;

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn handle_exec(program: &str, cmd_args: &[String]) -> Result<Value, String> {
    let output = Command::new(program)
        .args(cmd_args)
        .output()
        .map_err(|e| format!("exec: failed to launch '{program}': {e}"))?;
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "terminated".to_string());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        };
        return Err(format!("exec '{program}' exited with {code}: {detail}"));
    }
    Ok(Value::String(
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

pub fn handle_powershell(script: &str) -> Result<Value, String> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .output()
        .map_err(|e| format!("powershell: failed to launch powershell.exe: {e}"))?;
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "terminated".to_string());
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "powershell exited with {code}: {}",
            stderr.trim()
        ));
    }
    Ok(Value::String(
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsStr;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_CONFIG, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_DWORD,
        REG_EXPAND_SZ, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ,
    };
    use windows_sys::Win32::Security::SC_HANDLE;
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, ControlService, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
        QueryServiceStatusEx, StartServiceW, ENUM_SERVICE_STATUS_PROCESSW, SC_ENUM_PROCESS_INFO,
        SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SC_STATUS_PROCESS_INFO,
        SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP, SERVICE_PAUSED, SERVICE_PAUSE_PENDING,
        SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING,
        SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED,
        SERVICE_STOP_PENDING, SERVICE_WIN32,
    };
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNameDnsHostname, GetComputerNameExW, GetSystemInfo, GetTickCount64,
        GlobalMemoryStatusEx, MEMORYSTATUSEX, PROCESSOR_ARCHITECTURE_AMD64,
        PROCESSOR_ARCHITECTURE_ARM64, PROCESSOR_ARCHITECTURE_INTEL, SYSTEM_INFO,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct HkeyGuard(HKEY);
    impl Drop for HkeyGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    struct ScHandleGuard(SC_HANDLE);
    impl Drop for ScHandleGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    CloseServiceHandle(self.0);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn from_wide_nul(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    unsafe fn from_pwstr(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        String::from_utf16_lossy(slice)
    }

    fn last_os_error(ctx: &str) -> String {
        format!("{ctx}: {}", io::Error::last_os_error())
    }

    fn win32_err(ctx: &str, code: u32) -> String {
        format!(
            "{ctx}: {} (code {code})",
            io::Error::from_raw_os_error(code as i32)
        )
    }

    fn computer_name() -> String {
        let mut size: u32 = 0;
        unsafe {
            GetComputerNameExW(ComputerNameDnsHostname, null_mut(), &mut size);
        }
        if size == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; size as usize];
        let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut size) };
        if ok != 0 {
            from_wide_nul(&buf[..size as usize])
        } else {
            String::new()
        }
    }

    fn windows_version_string() -> String {
        let key = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let product = reg_get(key, "ProductName")
            .ok()
            .and_then(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            })
            .unwrap_or_else(|| "Windows".to_string());
        let display = reg_get(key, "DisplayVersion")
            .ok()
            .and_then(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            })
            .unwrap_or_default();
        let build = reg_get(key, "CurrentBuildNumber")
            .ok()
            .and_then(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            })
            .unwrap_or_default();
        match (display.is_empty(), build.is_empty()) {
            (false, false) => format!("{product} {display} (Build {build})"),
            (true, false) => format!("{product} (Build {build})"),
            (false, true) => format!("{product} {display}"),
            (true, true) => product,
        }
    }

    pub fn sysinfo() -> Result<Value, String> {
        let name = computer_name();
        let os_version = windows_version_string();

        let mut si: SYSTEM_INFO = unsafe { zeroed() };
        unsafe {
            GetSystemInfo(&mut si);
        }
        let arch = unsafe {
            match si.Anonymous.Anonymous.wProcessorArchitecture {
                PROCESSOR_ARCHITECTURE_AMD64 => "x86_64",
                PROCESSOR_ARCHITECTURE_ARM64 => "aarch64",
                PROCESSOR_ARCHITECTURE_INTEL => "x86",
                _ => "unknown",
            }
        };
        let cpu_count = si.dwNumberOfProcessors;

        let mut mem: MEMORYSTATUSEX = unsafe { zeroed() };
        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        let (total_mb, avail_mb, mem_load) = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
            (
                mem.ullTotalPhys / (1024 * 1024),
                mem.ullAvailPhys / (1024 * 1024),
                mem.dwMemoryLoad,
            )
        } else {
            (0, 0, 0)
        };

        let uptime_ms = unsafe { GetTickCount64() };

        let json = format!(
            "{{\"computer_name\":{},\"os_version\":{},\"arch\":{},\"cpu_count\":{},\"total_memory_mb\":{},\"avail_memory_mb\":{},\"memory_load_pct\":{},\"uptime_ms\":{}}}",
            json_escape(&name),
            json_escape(&os_version),
            json_escape(arch),
            cpu_count,
            total_mb,
            avail_mb,
            mem_load,
            uptime_ms,
        );
        Ok(Value::String(json))
    }

    pub fn processes(filter: Option<&str>) -> Result<Value, String> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap == 0 {
            return Err(last_os_error("CreateToolhelp32Snapshot failed"));
        }
        let _guard = HandleGuard(snap);

        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        let filter_lower = filter.map(|f| f.to_lowercase());
        let mut items = Vec::new();

        if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
            loop {
                let name = from_wide_nul(&entry.szExeFile);
                let matched = match &filter_lower {
                    Some(f) => name.to_lowercase().contains(f),
                    None => true,
                };
                if matched {
                    let json = format!(
                        "{{\"pid\":{},\"ppid\":{},\"threads\":{},\"name\":{}}}",
                        entry.th32ProcessID,
                        entry.th32ParentProcessID,
                        entry.cntThreads,
                        json_escape(&name),
                    );
                    items.push(Value::String(json));
                }
                if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                    break;
                }
            }
        }

        Ok(Value::Array(items))
    }

    pub fn kill_process(pid: u32) -> Result<Value, String> {
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if handle == 0 {
            return Err(last_os_error(&format!("OpenProcess(pid={pid}) failed")));
        }
        let _guard = HandleGuard(handle);
        if unsafe { TerminateProcess(handle, 1) } == 0 {
            return Err(last_os_error(&format!("TerminateProcess(pid={pid}) failed")));
        }
        Ok(Value::Bool(true))
    }

    pub fn open_shell(target: &str, params: Option<&str>) -> Result<Value, String> {
        let verb_w = to_wide("open");
        let target_w = to_wide(target);
        let params_w = params.map(to_wide);
        let params_ptr = params_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null());

        let rc = unsafe {
            ShellExecuteW(
                0,
                verb_w.as_ptr(),
                target_w.as_ptr(),
                params_ptr,
                null(),
                SW_SHOWNORMAL,
            )
        };
        if rc <= 32 {
            return Err(format!("ShellExecuteW('{target}') failed with code {rc}"));
        }
        Ok(Value::Bool(true))
    }

    fn parse_registry_path(path: &str) -> Result<(HKEY, String), String> {
        let normalized = path.replace('/', "\\");
        let (root_str, subkey) = match normalized.split_once('\\') {
            Some((r, s)) => (r, s.to_string()),
            None => (normalized.as_str(), String::new()),
        };
        let root = match root_str.to_ascii_uppercase().as_str() {
            "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
            "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
            "HKCR" | "HKEY_CLASSES_ROOT" => HKEY_CLASSES_ROOT,
            "HKU" | "HKEY_USERS" => HKEY_USERS,
            "HKCC" | "HKEY_CURRENT_CONFIG" => HKEY_CURRENT_CONFIG,
            other => {
                return Err(format!(
                    "unsupported registry root '{other}' (use HKCU, HKLM, HKCR, HKU, or HKCC)"
                ))
            }
        };
        Ok((root, subkey))
    }

    pub fn reg_get(key_path: &str, value_name: &str) -> Result<Value, String> {
        let (root, subkey) = parse_registry_path(key_path)?;
        let subkey_w = to_wide(&subkey);
        let value_w = to_wide(value_name);

        let mut hkey: HKEY = 0;
        let rc = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(&format!("RegOpenKeyExW('{key_path}')"), rc));
        }
        let _guard = HkeyGuard(hkey);

        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                null_mut(),
                &mut reg_type,
                null_mut(),
                &mut byte_len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(
                &format!("RegQueryValueExW('{key_path}\\{value_name}')"),
                rc,
            ));
        }

        let mut buf = vec![0u8; byte_len as usize];
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                null_mut(),
                &mut reg_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(
                &format!("RegQueryValueExW('{key_path}\\{value_name}')"),
                rc,
            ));
        }
        buf.truncate(byte_len as usize);

        match reg_type {
            REG_SZ | REG_EXPAND_SZ => {
                let u16s: Vec<u16> = buf
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                Ok(Value::String(from_wide_nul(&u16s)))
            }
            REG_DWORD => {
                if buf.len() < 4 {
                    return Err("invalid REG_DWORD length".to_string());
                }
                let n = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                Ok(Value::Int(n as i64))
            }
            REG_QWORD => {
                if buf.len() < 8 {
                    return Err("invalid REG_QWORD length".to_string());
                }
                let n = u64::from_le_bytes([
                    buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
                ]);
                Ok(Value::Int(n as i64))
            }
            REG_MULTI_SZ => {
                let u16s: Vec<u16> = buf
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let mut items = Vec::new();
                for part in u16s.split(|&c| c == 0) {
                    if !part.is_empty() {
                        items.push(Value::String(String::from_utf16_lossy(part)));
                    }
                }
                Ok(Value::Array(items))
            }
            other => {
                let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
                Ok(Value::String(format!("reg_type({other}):{hex}")))
            }
        }
    }

    pub fn reg_set(key_path: &str, value_name: &str, value: &Value) -> Result<Value, String> {
        let (root, subkey) = parse_registry_path(key_path)?;
        let subkey_w = to_wide(&subkey);
        let value_w = to_wide(value_name);

        let mut hkey: HKEY = 0;
        let rc = unsafe {
            RegCreateKeyExW(
                root,
                subkey_w.as_ptr(),
                0,
                null_mut(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                null(),
                &mut hkey,
                null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(&format!("RegCreateKeyExW('{key_path}')"), rc));
        }
        let _guard = HkeyGuard(hkey);

        let (reg_type, bytes): (u32, Vec<u8>) = match value {
            Value::String(s) => {
                let w = to_wide(s);
                let mut b = Vec::with_capacity(w.len() * 2);
                for u in w {
                    b.extend_from_slice(&u.to_le_bytes());
                }
                (REG_SZ, b)
            }
            Value::Int(n) => {
                if *n >= 0 && *n <= u32::MAX as i64 {
                    (REG_DWORD, (*n as u32).to_le_bytes().to_vec())
                } else {
                    (REG_QWORD, (*n as u64).to_le_bytes().to_vec())
                }
            }
            Value::Bool(b) => (REG_DWORD, (if *b { 1u32 } else { 0u32 }).to_le_bytes().to_vec()),
            Value::Array(items) => {
                let mut w = Vec::new();
                for item in items {
                    let s = item.to_string();
                    w.extend(OsStr::new(&s).encode_wide());
                    w.push(0);
                }
                w.push(0);
                let mut b = Vec::with_capacity(w.len() * 2);
                for u in w {
                    b.extend_from_slice(&u.to_le_bytes());
                }
                (REG_MULTI_SZ, b)
            }
            other => {
                return Err(format!(
                    "reg_set: unsupported value type {other:?} (use string, int, bool, or array)"
                ))
            }
        };

        let rc = unsafe {
            RegSetValueExW(
                hkey,
                value_w.as_ptr(),
                0,
                reg_type,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(
                &format!("RegSetValueExW('{key_path}\\{value_name}')"),
                rc,
            ));
        }
        Ok(Value::Bool(true))
    }

    pub fn reg_delete(key_path: &str, value_name: &str) -> Result<Value, String> {
        let (root, subkey) = parse_registry_path(key_path)?;
        let subkey_w = to_wide(&subkey);
        let value_w = to_wide(value_name);

        let mut hkey: HKEY = 0;
        let rc = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(&format!("RegOpenKeyExW('{key_path}')"), rc));
        }
        let _guard = HkeyGuard(hkey);

        let rc = unsafe { RegDeleteValueW(hkey, value_w.as_ptr()) };
        if rc != ERROR_SUCCESS {
            return Err(win32_err(
                &format!("RegDeleteValueW('{key_path}\\{value_name}')"),
                rc,
            ));
        }
        Ok(Value::Bool(true))
    }

    fn service_state_name(state: u32) -> &'static str {
        match state {
            SERVICE_STOPPED => "stopped",
            SERVICE_START_PENDING => "start_pending",
            SERVICE_STOP_PENDING => "stop_pending",
            SERVICE_RUNNING => "running",
            SERVICE_CONTINUE_PENDING => "continue_pending",
            SERVICE_PAUSE_PENDING => "pause_pending",
            SERVICE_PAUSED => "paused",
            _ => "unknown",
        }
    }

    pub fn service_status(service_name: &str) -> Result<Value, String> {
        let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
        if scm == 0 {
            return Err(last_os_error("OpenSCManagerW failed"));
        }
        let _scm_guard = ScHandleGuard(scm);

        let name_w = to_wide(service_name);
        let svc = unsafe { OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_STATUS) };
        if svc == 0 {
            return Err(last_os_error(&format!(
                "OpenServiceW('{service_name}') failed"
            )));
        }
        let _svc_guard = ScHandleGuard(svc);

        let mut status: SERVICE_STATUS_PROCESS = unsafe { zeroed() };
        let mut needed: u32 = 0;
        let ok = unsafe {
            QueryServiceStatusEx(
                svc,
                SC_STATUS_PROCESS_INFO,
                &mut status as *mut _ as *mut u8,
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(last_os_error(&format!(
                "QueryServiceStatusEx('{service_name}') failed"
            )));
        }
        Ok(Value::String(
            service_state_name(status.dwCurrentState).to_string(),
        ))
    }

    pub fn service_start(service_name: &str) -> Result<Value, String> {
        let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
        if scm == 0 {
            return Err(last_os_error("OpenSCManagerW failed"));
        }
        let _scm_guard = ScHandleGuard(scm);

        let name_w = to_wide(service_name);
        let svc = unsafe { OpenServiceW(scm, name_w.as_ptr(), SERVICE_START) };
        if svc == 0 {
            return Err(last_os_error(&format!(
                "OpenServiceW('{service_name}') failed"
            )));
        }
        let _svc_guard = ScHandleGuard(svc);

        if unsafe { StartServiceW(svc, 0, null()) } == 0 {
            return Err(last_os_error(&format!(
                "StartServiceW('{service_name}') failed"
            )));
        }
        Ok(Value::Bool(true))
    }

    pub fn service_stop(service_name: &str) -> Result<Value, String> {
        let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
        if scm == 0 {
            return Err(last_os_error("OpenSCManagerW failed"));
        }
        let _scm_guard = ScHandleGuard(scm);

        let name_w = to_wide(service_name);
        let svc = unsafe { OpenServiceW(scm, name_w.as_ptr(), SERVICE_STOP) };
        if svc == 0 {
            return Err(last_os_error(&format!(
                "OpenServiceW('{service_name}') failed"
            )));
        }
        let _svc_guard = ScHandleGuard(svc);

        let mut status: SERVICE_STATUS = unsafe { zeroed() };
        if unsafe { ControlService(svc, SERVICE_CONTROL_STOP, &mut status) } == 0 {
            return Err(last_os_error(&format!(
                "ControlService(STOP, '{service_name}') failed"
            )));
        }
        Ok(Value::Bool(true))
    }

    pub fn services(filter: Option<&str>) -> Result<Value, String> {
        let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_ENUMERATE_SERVICE) };
        if scm == 0 {
            return Err(last_os_error("OpenSCManagerW failed"));
        }
        let _scm_guard = ScHandleGuard(scm);

        let mut bytes_needed: u32 = 0;
        let mut count: u32 = 0;
        let mut resume_handle: u32 = 0;
        unsafe {
            EnumServicesStatusExW(
                scm,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                null_mut(),
                0,
                &mut bytes_needed,
                &mut count,
                &mut resume_handle,
                null(),
            );
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_MORE_DATA as i32) && bytes_needed == 0 {
            return Err(format!("EnumServicesStatusExW failed: {err}"));
        }

        let mut buf = vec![0u8; bytes_needed as usize];
        resume_handle = 0;
        let ok = unsafe {
            EnumServicesStatusExW(
                scm,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_needed,
                &mut count,
                &mut resume_handle,
                null(),
            )
        };
        if ok == 0 {
            return Err(last_os_error("EnumServicesStatusExW failed"));
        }

        let entries = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW,
                count as usize,
            )
        };
        let filter_lower = filter.map(|f| f.to_lowercase());
        let mut items = Vec::new();
        for entry in entries {
            let name = unsafe { from_pwstr(entry.lpServiceName) };
            let display = unsafe { from_pwstr(entry.lpDisplayName) };
            let matched = match &filter_lower {
                Some(f) => {
                    name.to_lowercase().contains(f) || display.to_lowercase().contains(f)
                }
                None => true,
            };
            if matched {
                let state = service_state_name(entry.ServiceStatusProcess.dwCurrentState);
                let json = format!(
                    "{{\"name\":{},\"display_name\":{},\"state\":{},\"pid\":{}}}",
                    json_escape(&name),
                    json_escape(&display),
                    json_escape(state),
                    entry.ServiceStatusProcess.dwProcessId,
                );
                items.push(Value::String(json));
            }
        }
        Ok(Value::Array(items))
    }
}

#[cfg(not(windows))]
mod imp {
    use mutonse::value::Value;

    fn unsupported(op: &str) -> Result<Value, String> {
        Err(format!(
            "muton-plugin-os-windows: '{op}' is only supported on Windows"
        ))
    }

    pub fn sysinfo() -> Result<Value, String> {
        unsupported("sysinfo")
    }
    pub fn processes(_filter: Option<&str>) -> Result<Value, String> {
        unsupported("processes")
    }
    pub fn kill_process(_pid: u32) -> Result<Value, String> {
        unsupported("kill")
    }
    pub fn open_shell(_target: &str, _params: Option<&str>) -> Result<Value, String> {
        unsupported("open")
    }
    pub fn reg_get(_key_path: &str, _value_name: &str) -> Result<Value, String> {
        unsupported("reg_get")
    }
    pub fn reg_set(_key_path: &str, _value_name: &str, _value: &Value) -> Result<Value, String> {
        unsupported("reg_set")
    }
    pub fn reg_delete(_key_path: &str, _value_name: &str) -> Result<Value, String> {
        unsupported("reg_delete")
    }
    pub fn service_status(_service_name: &str) -> Result<Value, String> {
        unsupported("service_status")
    }
    pub fn service_start(_service_name: &str) -> Result<Value, String> {
        unsupported("service_start")
    }
    pub fn service_stop(_service_name: &str) -> Result<Value, String> {
        unsupported("service_stop")
    }
    pub fn services(_filter: Option<&str>) -> Result<Value, String> {
        unsupported("services")
    }
}

pub use imp::{
    kill_process, open_shell, processes, reg_delete, reg_get, reg_set, service_start,
    service_status, service_stop, services, sysinfo,
};

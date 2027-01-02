//! Minimal HTTP/1.1 client with explicit outcome classification (ADR-023, v0.3.0).
//!
//! Distinguishes:
//! - **Success**: complete HTTP response received (`2xx` for `get`/`post`/`request`, any status for `status`)
//! - **Definite non-execution (retryable)**: `net.unreachable`, `net.connect_timeout`
//! - **Definite remote failure (retryable)**: `http.status` (non-`2xx`)
//! - **Invalid URL or response (non-retryable)**: `net.protocol_error`
//! - **Unknown outcome**: `net.timeout`, `net.response_lost` (retryable), `net.cancelled` (non-retryable)

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::executor::RuntimeError;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const UNKNOWN_OUTCOME_HINT: &str =
    "outcome unknown: the server may have executed the request, so sending it again may repeat it";

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

pub fn is_unknown_outcome_code(code: &str) -> bool {
    matches!(code, "net.timeout" | "net.response_lost" | "net.cancelled")
}

/// `retry(N)` runs as written, so it also repeats requests whose outcome is unknown; scripts guard
/// against duplicates themselves (ADR-023 2.1). Only a deliberate cancellation is not repeated.
pub(crate) fn unknown_outcome_error(code: &str, msg: impl Into<String>) -> RuntimeError {
    let mut err = RuntimeError::with_code(code, msg).with_hint(UNKNOWN_OUTCOME_HINT);
    err.retryable = code != "net.cancelled";
    err
}

#[derive(Debug)]
struct ParsedUrl {
    host: String,
    port: u16,
    host_header: String,
    target: String,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, RuntimeError> {
    if url.chars().any(char::is_whitespace) {
        return Err(RuntimeError::with_code(
            "net.protocol_error",
            format!("invalid URL '{url}': contains whitespace"),
        ));
    }
    let rest = if let Some(r) = url.strip_prefix("http://") {
        r
    } else if url.starts_with("https://") {
        return Err(RuntimeError::with_code(
            "net.protocol_error",
            format!("https:// (TLS) is not yet supported in muton.http (planned for v0.8.0): '{url}'"),
        ));
    } else {
        return Err(RuntimeError::with_code(
            "net.protocol_error",
            format!("unsupported or missing URL scheme in '{url}' (expected 'http://')"),
        ));
    };

    let no_frag = rest.split('#').next().unwrap_or(rest);
    let (authority, target) = match no_frag.find(['/', '?']) {
        Some(idx) => {
            let auth = &no_frag[..idx];
            let tail = &no_frag[idx..];
            if tail.starts_with('?') {
                (auth, format!("/{tail}"))
            } else {
                (auth, tail.to_string())
            }
        }
        None => (no_frag, "/".to_string()),
    };

    if authority.is_empty() {
        return Err(RuntimeError::with_code(
            "net.protocol_error",
            format!("invalid URL '{url}': missing host"),
        ));
    }

    let (host, port, host_header) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']').ok_or_else(|| {
            RuntimeError::with_code(
                "net.protocol_error",
                format!("invalid IPv6 host in URL '{url}'"),
            )
        })?;
        let h = &after_open[..close];
        let rem = &after_open[close + 1..];
        let p = if rem.is_empty() {
            80
        } else if let Some(port_s) = rem.strip_prefix(':') {
            port_s.parse::<u16>().map_err(|_| {
                RuntimeError::with_code(
                    "net.protocol_error",
                    format!("invalid port '{port_s}' in URL '{url}'"),
                )
            })?
        } else {
            return Err(RuntimeError::with_code(
                "net.protocol_error",
                format!("invalid authority '{authority}' in URL '{url}'"),
            ));
        };
        let hh = if p == 80 {
            format!("[{h}]")
        } else {
            format!("[{h}]:{p}")
        };
        (h.to_string(), p, hh)
    } else if let Some((h, port_s)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err(RuntimeError::with_code(
                "net.protocol_error",
                format!("invalid URL '{url}': missing host"),
            ));
        }
        let p = port_s.parse::<u16>().map_err(|_| {
            RuntimeError::with_code(
                "net.protocol_error",
                format!("invalid port '{port_s}' in URL '{url}'"),
            )
        })?;
        let hh = if p == 80 {
            h.to_string()
        } else {
            format!("{h}:{p}")
        };
        (h.to_string(), p, hh)
    } else {
        (authority.to_string(), 80, authority.to_string())
    };

    Ok(ParsedUrl {
        host,
        port,
        host_header,
        target,
    })
}

fn remaining_budget(deadline: Instant, url: &str) -> Result<Duration, RuntimeError> {
    let now = Instant::now();
    if now >= deadline {
        Err(unknown_outcome_error(
            "net.timeout",
            format!("HTTP request to '{url}' timed out waiting for response"),
        ))
    } else {
        Ok(deadline - now)
    }
}

fn check_cancelled(cancel: Option<&AtomicBool>, url: &str) -> Result<(), RuntimeError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        Err(unknown_outcome_error(
            "net.cancelled",
            format!("HTTP request to '{url}' was cancelled"),
        ))
    } else {
        Ok(())
    }
}

fn is_timeout_io(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

/// Headers the client sets itself, because they describe the connection and the body length.
const RESERVED_HEADERS: [&str; 5] =
    ["host", "connection", "content-length", "transfer-encoding", "expect"];

/// Header lines to send, or an error for names and values that would break the request.
fn header_lines(headers: &[(String, String)]) -> Result<String, RuntimeError> {
    let invalid = |msg: String| RuntimeError::with_code("net.protocol_error", msg);
    let mut out = String::new();
    for (name, value) in headers {
        // RFC 9110 5.6.2 (token)
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return Err(invalid(format!("invalid HTTP header name {name:?}")));
        }
        if RESERVED_HEADERS.iter().any(|r| name.eq_ignore_ascii_case(r)) {
            return Err(invalid(format!("HTTP header '{name}' is set by muton.http itself")));
        }
        // The value is not shown: it may be a credential.
        if value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(invalid(format!("the value of HTTP header '{name}' contains a control character")));
        }
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    Ok(out)
}

pub fn send_request(
    method: &str,
    url: &str,
    body: &str,
    timeout_ms: i64,
    cancel: Option<&AtomicBool>,
) -> Result<HttpResponse, RuntimeError> {
    send_request_with_headers(method, url, &[], body, timeout_ms, cancel)
}

pub fn send_request_with_headers(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &str,
    timeout_ms: i64,
    cancel: Option<&AtomicBool>,
) -> Result<HttpResponse, RuntimeError> {
    if timeout_ms <= 0 {
        return Err(RuntimeError::with_code(
            "type.mismatch",
            format!("muton.http timeout_ms must be > 0, got {timeout_ms}"),
        ));
    }
    let method_upper = method.trim().to_ascii_uppercase();
    if method_upper.is_empty()
        || !method_upper
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'-')
    {
        return Err(RuntimeError::with_code(
            "net.protocol_error",
            format!("invalid HTTP method '{method}'"),
        ));
    }
    let parsed = parse_http_url(url)?;
    let mut extra = header_lines(headers)?;
    let own_deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let deadline = crate::net_limit::current().map_or(own_deadline, |limit| limit.min(own_deadline));

    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(RuntimeError::with_code(
            "net.cancelled",
            format!("HTTP request to '{url}' was cancelled before connecting"),
        ));
    }

    // 1. Resolve & connect (failures here mean request was definitely never sent -> retryable)
    let addr = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| {
            RuntimeError::retryable(
                "net.unreachable",
                format!("DNS resolution failed for '{}:{}': {e}", parsed.host, parsed.port),
            )
        })?
        .next()
        .ok_or_else(|| {
            RuntimeError::retryable(
                "net.unreachable",
                format!("no socket addresses resolved for '{}:{}'", parsed.host, parsed.port),
            )
        })?;

    let connect_budget = deadline.saturating_duration_since(Instant::now());
    if connect_budget.is_zero() {
        return Err(RuntimeError::retryable(
            "net.connect_timeout",
            format!("HTTP connect timeout before reaching '{url}'"),
        ));
    }

    let mut stream = TcpStream::connect_timeout(&addr, connect_budget).map_err(|e| {
        if is_timeout_io(&e) {
            RuntimeError::retryable(
                "net.connect_timeout",
                format!("HTTP connect timed out reaching '{url}': {e}"),
            )
        } else {
            RuntimeError::retryable(
                "net.unreachable",
                format!("HTTP connection refused/unreachable for '{url}': {e}"),
            )
        }
    })?;
    let _ = stream.set_nodelay(true);

    // 2. Write HTTP/1.1 request (after connect succeeds, any failure conservatively treats outcome as unknown)
    if !(body.is_empty() && matches!(method_upper.as_str(), "GET" | "HEAD" | "DELETE")) {
        if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type")) {
            extra.push_str("Content-Type: text/plain; charset=utf-8\r\n");
        }
        extra.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    let req_bytes = format!(
        "{method_upper} {} HTTP/1.1\r\nHost: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        parsed.target, parsed.host_header
    );

    check_cancelled(cancel, url)?;
    let write_budget = remaining_budget(deadline, url)?;
    stream.set_write_timeout(Some(write_budget)).map_err(|e| {
        unknown_outcome_error(
            "net.response_lost",
            format!("failed to configure write timeout for '{url}': {e}"),
        )
    })?;
    stream.write_all(req_bytes.as_bytes()).map_err(|e| {
        if is_timeout_io(&e) {
            unknown_outcome_error(
                "net.timeout",
                format!("HTTP request write timed out for '{url}': {e}"),
            )
        } else {
            unknown_outcome_error(
                "net.response_lost",
                format!("HTTP connection closed while sending request to '{url}': {e}"),
            )
        }
    })?;
    let _ = stream.flush();

    // 3. Read response headers. Interim 1xx responses (100 Continue, 103 Early Hints) may precede the
    //    final one even when not asked for (RFC 9110 15.2), so skip them. 101 cannot be followed by
    //    another HTTP response and is returned as is.
    let mut raw: Vec<u8> = Vec::with_capacity(1024);
    let mut buf = [0u8; 4096];
    let (header_end, status) = loop {
        if let Some(pos) = find_header_end(&raw) {
            let status = parse_status_line(header_str(&raw[..pos], url)?, url)?;
            if (100..200).contains(&status) && status != 101 {
                raw.drain(..pos + 4);
                continue;
            }
            break (pos, status);
        }
        check_cancelled(cancel, url)?;
        let budget = remaining_budget(deadline, url)?;
        let poll = if cancel.is_some() {
            budget.min(Duration::from_millis(25))
        } else {
            budget
        };
        let _ = stream.set_read_timeout(Some(poll));

        match stream.read(&mut buf) {
            Ok(0) => {
                return Err(unknown_outcome_error(
                    "net.response_lost",
                    format!("HTTP server closed connection before sending response headers for '{url}'"),
                ));
            }
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_RESPONSE_BYTES {
                    return Err(RuntimeError::with_code(
                        "net.protocol_error",
                        format!("HTTP response headers exceeded size limit for '{url}'"),
                    ));
                }
            }
            Err(e) if is_timeout_io(&e) => {
                if cancel.is_some() && Instant::now() < deadline {
                    continue;
                }
                return Err(unknown_outcome_error(
                    "net.timeout",
                    format!("HTTP request to '{url}' timed out waiting for response headers"),
                ));
            }
            Err(e) => {
                return Err(unknown_outcome_error(
                    "net.response_lost",
                    format!("HTTP connection lost waiting for response from '{url}': {e}"),
                ));
            }
        }
    };

    let lines = header_str(&raw[..header_end], url)?.split("\r\n").skip(1);

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = Some(val.parse::<usize>().map_err(|_| {
                    RuntimeError::with_code(
                        "net.protocol_error",
                        format!("invalid Content-Length '{val}' from '{url}'"),
                    )
                })?);
            } else if key == "transfer-encoding"
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let mut body_bytes = raw[header_end + 4..].to_vec();

    if method_upper == "HEAD" || matches!(status, 204 | 304) || (100..200).contains(&status) {
        return Ok(HttpResponse {
            status,
            body: String::new(),
        });
    }

    // 4. Read response body with exact truncation detection
    let decoded_body = if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&body_bytes).map_err(|e| {
                RuntimeError::with_code(
                    "net.protocol_error",
                    format!("invalid chunked HTTP response from '{url}': {e}"),
                )
            })? {
                break decoded;
            }
            check_cancelled(cancel, url)?;
            let budget = remaining_budget(deadline, url)?;
            let poll = if cancel.is_some() {
                budget.min(Duration::from_millis(25))
            } else {
                budget
            };
            let _ = stream.set_read_timeout(Some(poll));
            match stream.read(&mut buf) {
                Ok(0) => {
                    return Err(unknown_outcome_error(
                        "net.response_lost",
                        format!("HTTP chunked response from '{url}' ended prematurely"),
                    ));
                }
                Ok(n) => {
                    body_bytes.extend_from_slice(&buf[..n]);
                    if body_bytes.len() > MAX_RESPONSE_BYTES {
                        return Err(RuntimeError::with_code(
                            "net.protocol_error",
                            format!("HTTP response body exceeded size limit for '{url}'"),
                        ));
                    }
                }
                Err(e) if is_timeout_io(&e) => {
                    if cancel.is_some() && Instant::now() < deadline {
                        continue;
                    }
                    return Err(unknown_outcome_error(
                        "net.timeout",
                        format!("HTTP request to '{url}' timed out reading chunked body"),
                    ));
                }
                Err(e) => {
                    return Err(unknown_outcome_error(
                        "net.response_lost",
                        format!("HTTP connection lost reading chunked body from '{url}': {e}"),
                    ));
                }
            }
        }
    } else if let Some(expected_len) = content_length {
        if expected_len > MAX_RESPONSE_BYTES {
            return Err(RuntimeError::with_code(
                "net.protocol_error",
                format!("HTTP Content-Length {expected_len} exceeds limit for '{url}'"),
            ));
        }
        while body_bytes.len() < expected_len {
            check_cancelled(cancel, url)?;
            let budget = remaining_budget(deadline, url)?;
            let poll = if cancel.is_some() {
                budget.min(Duration::from_millis(25))
            } else {
                budget
            };
            let _ = stream.set_read_timeout(Some(poll));
            match stream.read(&mut buf) {
                Ok(0) => {
                    return Err(unknown_outcome_error(
                        "net.response_lost",
                        format!(
                            "HTTP response body truncated from '{url}' ({} of {expected_len} bytes received)",
                            body_bytes.len()
                        ),
                    ));
                }
                Ok(n) => body_bytes.extend_from_slice(&buf[..n]),
                Err(e) if is_timeout_io(&e) => {
                    if cancel.is_some() && Instant::now() < deadline {
                        continue;
                    }
                    return Err(unknown_outcome_error(
                        "net.timeout",
                        format!("HTTP request to '{url}' timed out reading body"),
                    ));
                }
                Err(e) => {
                    return Err(unknown_outcome_error(
                        "net.response_lost",
                        format!("HTTP connection lost reading body from '{url}': {e}"),
                    ));
                }
            }
        }
        body_bytes.truncate(expected_len);
        body_bytes
    } else {
        loop {
            check_cancelled(cancel, url)?;
            let budget = remaining_budget(deadline, url)?;
            let poll = if cancel.is_some() {
                budget.min(Duration::from_millis(25))
            } else {
                budget
            };
            let _ = stream.set_read_timeout(Some(poll));
            match stream.read(&mut buf) {
                Ok(0) => break body_bytes,
                Ok(n) => {
                    body_bytes.extend_from_slice(&buf[..n]);
                    if body_bytes.len() > MAX_RESPONSE_BYTES {
                        return Err(RuntimeError::with_code(
                            "net.protocol_error",
                            format!("HTTP response body exceeded size limit for '{url}'"),
                        ));
                    }
                }
                Err(e) if is_timeout_io(&e) => {
                    if cancel.is_some() && Instant::now() < deadline {
                        continue;
                    }
                    return Err(unknown_outcome_error(
                        "net.timeout",
                        format!("HTTP request to '{url}' timed out reading body"),
                    ));
                }
                Err(e) => {
                    return Err(unknown_outcome_error(
                        "net.response_lost",
                        format!("HTTP connection lost reading body from '{url}': {e}"),
                    ));
                }
            }
        }
    };

    Ok(HttpResponse {
        status,
        body: String::from_utf8_lossy(&decoded_body).into_owned(),
    })
}

pub fn ensure_success_body(resp: HttpResponse, url: &str) -> Result<String, RuntimeError> {
    if (200..300).contains(&resp.status) {
        Ok(resp.body)
    } else {
        let snippet: String = resp.body.chars().take(200).collect();
        Err(RuntimeError::retryable(
            "http.status",
            format!("HTTP {} from '{url}': {}", resp.status, snippet.trim()),
        ))
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn header_str<'a>(bytes: &'a [u8], url: &str) -> Result<&'a str, RuntimeError> {
    std::str::from_utf8(bytes).map_err(|_| {
        RuntimeError::with_code(
            "net.protocol_error",
            format!("HTTP response headers from '{url}' are not valid UTF-8"),
        )
    })
}

fn parse_status_line(headers: &str, url: &str) -> Result<u16, RuntimeError> {
    let line = headers.split("\r\n").next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(RuntimeError::with_code(
            "net.protocol_error",
            format!("invalid HTTP status line '{line}' from '{url}'"),
        ));
    }
    code_str.parse::<u16>().map_err(|_| {
        RuntimeError::with_code(
            "net.protocol_error",
            format!("invalid HTTP status code '{code_str}' from '{url}'"),
        )
    })
}

fn try_decode_chunked(data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(rel_crlf) = data[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = std::str::from_utf8(&data[pos..pos + rel_crlf])
            .map_err(|_| "non-UTF-8 chunk size".to_string())?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid chunk size '{hex}'"))?;
        pos += rel_crlf + 2;
        if size == 0 {
            if data.len() >= pos + 2 && &data[pos..pos + 2] == b"\r\n" {
                return Ok(Some(out));
            }
            if let Some(end) = data[pos..].windows(4).position(|w| w == b"\r\n\r\n") {
                let _ = end;
                return Ok(Some(out));
            }
            return Ok(None);
        }
        if data.len() < pos + size + 2 {
            return Ok(None);
        }
        out.extend_from_slice(&data[pos..pos + size]);
        if &data[pos + size..pos + size + 2] != b"\r\n" {
            return Err("missing CRLF after chunk payload".to_string());
        }
        pos += size + 2;
    }
}

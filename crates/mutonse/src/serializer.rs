//! Per-object serialization and restoration (`:serialize` / `:restore`)
//! supporting both human-readable text (`MUTON_TEXT_V1`) and compact Protobuf binary (`MTNB\x01`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use prost::Message;

use crate::pb;
use crate::state_file::{entry_value, object_entry};
use crate::value::{MAX_VALUE_NESTING, TOO_DEEP, Value, from_hex, to_hex};

pub const TEXT_HEADER: &str = "MUTON_TEXT_V1";
/// Header of text made from JSON (`muton.json:to_text`). JSON has one number type, so only data
/// under this header may put an integer into a member declared as `float`.
pub const TEXT_HEADER_JSON: &str = "MUTON_TEXT_V1 json";
pub const BINARY_MAGIC: &[u8; 5] = b"MTNB\x01";
/// Used instead when a `byte` or `byte[]` is inside, so that versions before 0.4.1, which would
/// read those as nothing, reject the data.
pub const BINARY_MAGIC_BYTES: &[u8; 5] = b"MTNB\x02";
pub const BINARY_HEX_PREFIX: &str = "MTNB1:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerializeFormat {
    Text,
    Binary,
}

/// Extract relative `(rel_path, Value)` entries under `prefix` from a working memory snapshot.
/// A single scalar object at `prefix` is stored under `"."`; child fields under `prefix.foo`
/// are stored as `"foo"`.
pub fn extract_entries(
    memory: &BTreeMap<String, Value>,
    prefix: &str,
) -> Result<Vec<(String, Value)>, String> {
    let prefix_dot = format!("{prefix}.");
    let mut entries = Vec::new();
    for (k, v) in memory {
        if k == prefix {
            entries.push((".".to_string(), v.clone()));
        } else if let Some(rel) = k.strip_prefix(&prefix_dot) {
            entries.push((rel.to_string(), v.clone()));
        }
    }
    if entries.is_empty() {
        return Err(format!("object '{prefix}' has no fields to serialize"));
    }
    Ok(entries)
}

/// Encode entries to the human-readable `MUTON_TEXT_V1` text format.
pub fn encode_text(entries: &[(String, Value)]) -> String {
    encode_text_with(TEXT_HEADER, entries)
}

/// Same as `encode_text`, marked as coming from JSON.
pub fn encode_json_text(entries: &[(String, Value)]) -> String {
    encode_text_with(TEXT_HEADER_JSON, entries)
}

fn encode_text_with(header: &str, entries: &[(String, Value)]) -> String {
    let mut out = String::from(header);
    out.push('\n');
    for (rel, val) in entries {
        out.push_str(rel);
        out.push('=');
        encode_value_text(val, &mut out);
        out.push('\n');
    }
    out
}

/// Whether serialized text was made from JSON.
fn is_json_text(input: &str) -> bool {
    input.lines().next().is_some_and(|l| l.trim() == TEXT_HEADER_JSON)
}

/// Decode entries from the `MUTON_TEXT_V1` text format.
pub fn decode_text(input: &str) -> Result<Vec<(String, Value)>, String> {
    let mut lines = input.lines();
    let header = lines
        .next()
        .map(str::trim)
        .ok_or_else(|| "empty serialized text payload".to_string())?;
    if header != TEXT_HEADER && header != TEXT_HEADER_JSON {
        return Err(format!(
            "invalid text serialization header '{header}' (expected '{TEXT_HEADER}')"
        ));
    }
    let mut entries = Vec::new();
    for (idx, raw_line) in lines.enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let (rel, val_str) = line.split_once('=').ok_or_else(|| {
            format!("invalid serialized line {}: missing '='", idx + 2)
        })?;
        let val = decode_value(val_str).map_err(|e| {
            if e == TOO_DEEP { e } else { format!("line {}: {e}", idx + 2) }
        })?;
        entries.push((rel.to_string(), val));
    }
    Ok(entries)
}

/// Encode entries to raw Protobuf binary bytes prefixed with `BINARY_MAGIC`.
pub fn encode_binary(object_name: &str, entries: &[(String, Value)]) -> Vec<u8> {
    let snap = pb::RootStateSnapshot {
        format_version: 1,
        engine_id: object_name.to_string(),
        objects: entries
            .iter()
            .map(|(rel, val)| object_entry(rel.clone(), val, 0))
            .collect(),
        ..Default::default()
    };
    let has_bytes = entries.iter().any(|(_, val)| val.has_bytes());
    let magic = if has_bytes { BINARY_MAGIC_BYTES } else { BINARY_MAGIC };
    let mut buf = Vec::with_capacity(magic.len() + snap.encoded_len());
    buf.extend_from_slice(magic);
    snap.encode(&mut buf).expect("protobuf encode to Vec never fails");
    buf
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.starts_with(BINARY_MAGIC) || bytes.starts_with(BINARY_MAGIC_BYTES)
}

/// Decode entries from raw Protobuf binary bytes prefixed with `BINARY_MAGIC`.
pub fn decode_binary(bytes: &[u8]) -> Result<Vec<(String, Value)>, String> {
    if !is_binary(bytes) {
        return Err("invalid binary serialization header (expected MTNB\\x01 or MTNB\\x02)".to_string());
    }
    let snap = pb::RootStateSnapshot::decode(&bytes[BINARY_MAGIC.len()..])
        .map_err(|e| format!("failed to decode binary object payload: {e}"))?;
    let mut entries = Vec::with_capacity(snap.objects.len());
    for item in snap.objects {
        let val = entry_value(&item)?;
        entries.push((item.path, val));
    }
    Ok(entries)
}

pub fn encode_binary_hex(object_name: &str, entries: &[(String, Value)]) -> String {
    format!("{BINARY_HEX_PREFIX}{}", to_hex(&encode_binary(object_name, entries)))
}

pub fn decode_binary_hex(s: &str) -> Result<Vec<(String, Value)>, String> {
    let hex = s
        .strip_prefix(BINARY_HEX_PREFIX)
        .ok_or_else(|| "missing binary hex prefix 'MTNB1:'".to_string())?;
    let bytes = from_hex(hex).map_err(|e| format!("invalid hex in binary payload: {e}"))?;
    decode_binary(&bytes)
}

/// High-level handler for `<target>:serialize(...)`.
pub fn serialize_object(
    memory: &BTreeMap<String, Value>,
    prefix: &str,
    args: &[Value],
) -> Result<Value, String> {
    let entries = extract_entries(memory, prefix)?;
    let (format, file_path) = parse_serialize_args(args)?;

    match (format, file_path) {
        (SerializeFormat::Text, None) => Ok(Value::str(encode_text(&entries))),
        (SerializeFormat::Binary, None) => Ok(Value::str(encode_binary_hex(prefix, &entries))),
        (SerializeFormat::Text, Some(path)) => {
            let text = encode_text(&entries);
            write_file_checked(&path, text.as_bytes())?;
            Ok(Value::str(path))
        }
        (SerializeFormat::Binary, Some(path)) => {
            let bytes = encode_binary(prefix, &entries);
            write_file_checked(&path, &bytes)?;
            Ok(Value::str(path))
        }
    }
}

/// High-level handler for `<target>:restore(...)`.
/// Returns `(full_path, Value)` pairs to write into memory and mark as mutated, and whether
/// the data came from JSON.
pub fn restore_object(
    prefix: &str,
    args: &[Value],
) -> Result<(Vec<(String, Value)>, bool), String> {
    let (explicit_fmt, source) = parse_restore_args(args)?;
    let mut from_json = false;
    let mut decode_text = |text: &str| {
        from_json = is_json_text(text);
        self::decode_text(text)
    };

    let entries = if let Some(fmt) = explicit_fmt {
        match fmt {
            SerializeFormat::Text => {
                if source.starts_with(TEXT_HEADER) {
                    decode_text(&source)?
                } else {
                    let content = fs::read_to_string(&source).map_err(|e| {
                        format!("failed to read text state file '{source}': {e}")
                    })?;
                    decode_text(&content)?
                }
            }
            SerializeFormat::Binary => {
                if source.starts_with(BINARY_HEX_PREFIX) {
                    decode_binary_hex(&source)?
                } else {
                    let bytes = fs::read(&source).map_err(|e| {
                        format!("failed to read binary state file '{source}': {e}")
                    })?;
                    decode_binary(&bytes)?
                }
            }
        }
    } else if source.starts_with(TEXT_HEADER) {
        decode_text(&source)?
    } else if source.starts_with(BINARY_HEX_PREFIX) {
        decode_binary_hex(&source)?
    } else if Path::new(&source).exists() {
        let bytes = fs::read(&source)
            .map_err(|e| format!("failed to read serialized file '{source}': {e}"))?;
        if is_binary(&bytes) {
            decode_binary(&bytes)?
        } else {
            let text = String::from_utf8(bytes)
                .map_err(|e| format!("serialized file '{source}' is neither valid binary nor UTF-8 text: {e}"))?;
            decode_text(&text)?
        }
    } else {
        return Err(format!(
            "restore argument is neither a recognized serialized payload nor an existing file: '{source}'"
        ));
    };

    let mut out = Vec::with_capacity(entries.len());
    for (rel, val) in entries {
        let full_path = if rel == "." {
            prefix.to_string()
        } else {
            format!("{prefix}.{rel}")
        };
        out.push((full_path, val));
    }
    Ok((out, from_json))
}

fn parse_serialize_args(args: &[Value]) -> Result<(SerializeFormat, Option<String>), String> {
    match args {
        [] => Ok((SerializeFormat::Text, None)),
        [Value::String(s)] => match s.as_str() {
            "text" | "txt" => Ok((SerializeFormat::Text, None)),
            "binary" | "bin" => Ok((SerializeFormat::Binary, None)),
            path => {
                let fmt = if path.ends_with(".bin") || path.ends_with(".mtnb") {
                    SerializeFormat::Binary
                } else {
                    SerializeFormat::Text
                };
                Ok((fmt, Some(path.to_string())))
            }
        },
        [Value::String(fmt_str), Value::String(path)] => {
            let fmt = parse_format_name(fmt_str)?;
            Ok((fmt, Some(path.to_string())))
        }
        _ => Err(
            "serialize expects (), (\"text\"|\"binary\"), (\"path\"), or (\"text\"|\"binary\", \"path\")"
                .to_string(),
        ),
    }
}

/// Whether `:serialize(args)` writes a file.
pub(crate) fn writes_file(args: &[Value]) -> bool {
    !matches!(parse_serialize_args(args), Ok((_, None)))
}

/// Whether `:restore(args)` gets the data itself, so that it does not open a file.
pub(crate) fn is_inline_restore(args: &[Value]) -> bool {
    match parse_restore_args(args) {
        Ok((Some(SerializeFormat::Text), src)) => src.starts_with(TEXT_HEADER),
        Ok((Some(SerializeFormat::Binary), src)) => src.starts_with(BINARY_HEX_PREFIX),
        Ok((None, src)) => src.starts_with(TEXT_HEADER) || src.starts_with(BINARY_HEX_PREFIX),
        Err(_) => false,
    }
}

fn parse_restore_args(args: &[Value]) -> Result<(Option<SerializeFormat>, String), String> {
    match args {
        [Value::String(src)] => Ok((None, src.to_string())),
        [Value::String(fmt_str), Value::String(src)] => {
            let fmt = parse_format_name(fmt_str)?;
            Ok((Some(fmt), src.to_string()))
        }
        _ => Err(
            "restore expects (data_or_path) or (\"text\"|\"binary\", data_or_path)".to_string(),
        ),
    }
}

fn parse_format_name(s: &str) -> Result<SerializeFormat, String> {
    match s {
        "text" | "txt" => Ok(SerializeFormat::Text),
        "binary" | "bin" => Ok(SerializeFormat::Binary),
        other => Err(format!(
            "unknown serialization format '{other}' (expected 'text' or 'binary')"
        )),
    }
}

fn write_file_checked(path: &str, bytes: &[u8]) -> Result<(), String> {
    let p = Path::new(path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
        }
    }
    fs::write(p, bytes).map_err(|e| format!("failed to write '{path}': {e}"))
}

// ----------------------------------------------------------------------------
// Text value codec
// ----------------------------------------------------------------------------

/// One value in the notation of `MUTON_TEXT_V1`.
pub(crate) fn encode_value(val: &Value) -> String {
    let mut out = String::new();
    encode_value_text(val, &mut out);
    out
}

pub(crate) fn decode_value(text: &str) -> Result<Value, String> {
    let mut cursor = TextCursor::new(text);
    let val = cursor.parse_value()?;
    cursor.skip_ws();
    if !cursor.is_eof() {
        return Err(format!("unexpected trailing characters '{}'", cursor.rest()));
    }
    Ok(val)
}

fn encode_value_text(val: &Value, out: &mut String) {
    match val {
        Value::Void => out.push_str("null"),
        Value::Bool(b) => {
            out.push_str("b:");
            out.push_str(if *b { "true" } else { "false" });
        }
        Value::Int(n) => {
            out.push_str("i:");
            out.push_str(&n.to_string());
        }
        Value::Float(f) => {
            out.push_str("f:");
            out.push_str(&f.to_string());
        }
        Value::String(s) => {
            out.push_str("s:\"");
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Byte(b) => {
            out.push_str("y:");
            out.push_str(&b.to_string());
        }
        Value::Bytes(items) => {
            out.push_str("x:\"");
            out.push_str(&to_hex(items));
            out.push('"');
        }
        Value::Array(items) => {
            out.push_str("a:[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode_value_text(item, out);
            }
            out.push(']');
        }
    }
}

struct TextCursor<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> TextCursor<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0, depth: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.src.as_bytes().get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        let rest = self.rest();
        if let Some(_) = rest.strip_prefix("null") {
            self.pos += 4;
            return Ok(Value::Void);
        }
        if rest.starts_with("b:") {
            self.pos += 2;
            if self.rest().starts_with("true") {
                self.pos += 4;
                return Ok(Value::Bool(true));
            } else if self.rest().starts_with("false") {
                self.pos += 5;
                return Ok(Value::Bool(false));
            }
            return Err(format!("invalid boolean token near '{}'", self.rest()));
        }
        if rest.starts_with("i:") {
            self.pos += 2;
            let token = self.take_until_delim();
            let n = token
                .parse::<i64>()
                .map_err(|e| format!("invalid integer '{token}': {e}"))?;
            return Ok(Value::Int(n));
        }
        if rest.starts_with("y:") {
            self.pos += 2;
            let token = self.take_until_delim();
            let b = token
                .parse::<u8>()
                .map_err(|e| format!("invalid byte '{token}': {e}"))?;
            return Ok(Value::Byte(b));
        }
        if let Some(hex) = rest.strip_prefix("x:\"") {
            let (hex, _) = hex
                .split_once('"')
                .ok_or_else(|| "unterminated bytes in serialized text".to_string())?;
            self.pos += hex.len() + 4;
            return from_hex(hex).map(Value::bytes).map_err(|e| format!("invalid bytes: {e}"));
        }
        if rest.starts_with("f:") {
            self.pos += 2;
            let token = self.take_until_delim();
            let f = token
                .parse::<f64>()
                .map_err(|e| format!("invalid float '{token}': {e}"))?;
            return Ok(Value::Float(f));
        }
        if rest.starts_with("s:\"") {
            self.pos += 3;
            let mut out = String::new();
            let bytes = self.src.as_bytes();
            while self.pos < bytes.len() {
                let b = bytes[self.pos];
                if b == b'"' {
                    self.pos += 1;
                    return Ok(Value::str(out));
                }
                if b == b'\\' {
                    self.pos += 1;
                    let esc = *bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated string escape".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        other => return Err(format!("unknown escape \\{}", other as char)),
                    }
                } else {
                    let ch = self.rest().chars().next().unwrap();
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
            return Err("unterminated string literal in serialized text".to_string());
        }
        if rest.starts_with("a:[") {
            self.pos += 3;
            self.depth += 1;
            if self.depth > MAX_VALUE_NESTING {
                return Err(TOO_DEEP.to_string());
            }
            let mut items = Vec::new();
            self.skip_ws();
            if self.rest().starts_with(']') {
                self.pos += 1;
                self.depth -= 1;
                return Ok(Value::array(items));
            }
            loop {
                items.push(self.parse_value()?);
                self.skip_ws();
                if self.rest().starts_with(',') {
                    self.pos += 1;
                } else if self.rest().starts_with(']') {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Value::array(items));
                } else {
                    return Err(format!("expected ',' or ']' in array near '{}'", self.rest()));
                }
            }
        }
        Err(format!("unexpected serialized value near '{}'", rest))
    }

    fn take_until_delim(&mut self) -> &'a str {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        while self.pos < bytes.len()
            && !matches!(bytes[self.pos], b',' | b']' | b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
        &self.src[start..self.pos]
    }
}

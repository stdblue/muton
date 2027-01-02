//! Text formats exchanged with other programs: `muton.csv`, `muton.toml` and `muton.yaml` (v0.4.1).
//!
//! TOML and YAML go through the same tree and serialized text as `muton.json`, so nesting, special
//! keys and declared types behave the same. Unlike JSON, both formats tell `1` from `1.0`, so the
//! text is not marked as JSON and an integer does not enter a `float` member.

use std::collections::{BTreeMap, HashMap};

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};
use yaml_rust2::{Yaml, YamlEmitter};

use crate::executor::RuntimeError;
use crate::native::{
    JSON_NULL_SENTINEL, JsonNode, NativeRegistry, check_arity, entries_to_json_node,
    expect_int_arg, expect_str_arg, flatten_json_node,
};
use crate::serializer;
use crate::value::{MAX_VALUE_NESTING, TOO_DEEP, Value, from_hex, to_hex, visible_text};

pub(crate) fn register_builtins(reg: &mut NativeRegistry) {
    register_csv(reg);
    register_bytes(reg);
    register_compress(reg);
    register_tree_format(reg, "muton.toml", parse_toml, write_toml);
    register_tree_format(reg, "muton.yaml", parse_yaml, write_yaml);
}

fn expect_bytes_arg<'a>(fn_name: &str, args: &'a [Value], idx: usize) -> Result<&'a [u8], RuntimeError> {
    match &args[idx] {
        Value::Bytes(bytes) => Ok(bytes),
        other => Err(RuntimeError::with_code(
            "type.mismatch",
            format!("{fn_name}: argument {} must be byte[], got {other:?}", idx + 1),
        )),
    }
}

/// `muton.bytes`: `byte[]` and the other types, always converted by name (ADR-028).
fn register_bytes(reg: &mut NativeRegistry) {
    // muton.bytes:from_utf8(text) -> byte[]
    reg.register("muton.bytes", "from_utf8", |args| {
        check_arity("muton.bytes:from_utf8", args, 1)?;
        Ok(Value::bytes(expect_str_arg("muton.bytes:from_utf8", args, 0)?.as_bytes().to_vec()))
    });
    // muton.bytes:to_utf8(bytes) -> string
    reg.register("muton.bytes", "to_utf8", |args| {
        check_arity("muton.bytes:to_utf8", args, 1)?;
        let bytes = expect_bytes_arg("muton.bytes:to_utf8", args, 0)?;
        std::str::from_utf8(bytes).map(Value::str).map_err(|e| {
            RuntimeError::with_code(
                "value.invalid_utf8",
                format!("muton.bytes:to_utf8: not UTF-8 text at byte {}", e.valid_up_to()),
            )
        })
    });
    // muton.bytes:from_hex(text) -> byte[]
    reg.register("muton.bytes", "from_hex", |args| {
        check_arity("muton.bytes:from_hex", args, 1)?;
        from_hex(expect_str_arg("muton.bytes:from_hex", args, 0)?)
            .map(Value::bytes)
            .map_err(|e| invalid_format("muton.bytes:from_hex", e))
    });
    // muton.bytes:to_hex(bytes) -> string (lower case)
    reg.register("muton.bytes", "to_hex", |args| {
        check_arity("muton.bytes:to_hex", args, 1)?;
        Ok(Value::str(to_hex(expect_bytes_arg("muton.bytes:to_hex", args, 0)?)))
    });
    // muton.bytes:to_array(bytes) -> array of integers
    reg.register("muton.bytes", "to_array", |args| {
        check_arity("muton.bytes:to_array", args, 1)?;
        let bytes = expect_bytes_arg("muton.bytes:to_array", args, 0)?;
        Ok(Value::array(bytes.iter().map(|b| Value::Int(i64::from(*b))).collect()))
    });
    // muton.bytes:concat(a, b) -> byte[]
    reg.register("muton.bytes", "concat", |args| {
        check_arity("muton.bytes:concat", args, 2)?;
        let a = expect_bytes_arg("muton.bytes:concat", args, 0)?;
        let b = expect_bytes_arg("muton.bytes:concat", args, 1)?;
        Ok(Value::bytes([a, b].concat()))
    });
    // muton.bytes:slice(bytes, start, end) -> byte[] (`end` is not included)
    reg.register("muton.bytes", "slice", |args| {
        check_arity("muton.bytes:slice", args, 3)?;
        let bytes = expect_bytes_arg("muton.bytes:slice", args, 0)?;
        let start = expect_int_arg("muton.bytes:slice", args, 1)?;
        let end = expect_int_arg("muton.bytes:slice", args, 2)?;
        let part = match (usize::try_from(start), usize::try_from(end)) {
            (Ok(s), Ok(e)) => bytes.get(s..e),
            _ => None,
        };
        part.map(|p| Value::bytes(p.to_vec())).ok_or_else(|| {
            RuntimeError::with_code(
                "value.out_of_range",
                format!("muton.bytes:slice: {start} to {end} is outside of {} bytes", bytes.len()),
            )
        })
    });
}

/// Most bytes one call may expand to unless the script sets its own limit. A few kilobytes of
/// compressed data can otherwise fill the memory.
const MAX_EXPANDED: i64 = 256 * 1024 * 1024;

fn invalid_format(fn_name: &str, detail: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::with_code("value.invalid_format", format!("{fn_name}: {detail}"))
}

/// `muton.compress`: gzip (RFC 1952) and zlib (RFC 1950), from `byte[]` to `byte[]`.
fn register_compress(reg: &mut NativeRegistry) {
    use flate2::Compression;
    use std::io::Write;
    reg.register("muton.compress", "gzip", |args| {
        check_arity("muton.compress:gzip", args, 1)?;
        let data = expect_bytes_arg("muton.compress:gzip", args, 0)?;
        // No time stamp: the same input always gives the same output.
        let mut out = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
        out.write_all(data)
            .and_then(|()| out.finish())
            .map(Value::bytes)
            .map_err(|e| invalid_format("muton.compress:gzip", e))
    });
    reg.register("muton.compress", "zlib", |args| {
        check_arity("muton.compress:zlib", args, 1)?;
        let data = expect_bytes_arg("muton.compress:zlib", args, 0)?;
        let mut out = flate2::write::ZlibEncoder::new(Vec::new(), Compression::default());
        out.write_all(data)
            .and_then(|()| out.finish())
            .map(Value::bytes)
            .map_err(|e| invalid_format("muton.compress:zlib", e))
    });
    type Expand = fn(&[u8], u64) -> std::io::Result<Vec<u8>>;
    for (name, with_limit, expand) in [
        ("gunzip", "gunzip_with", gunzip as Expand),
        ("unzlib", "unzlib_with", unzlib as Expand),
    ] {
        reg.register("muton.compress", name, move |args| {
            check_arity(&format!("muton.compress:{name}"), args, 1)?;
            expand_arg(&format!("muton.compress:{name}"), args, MAX_EXPANDED, expand)
        });
        // The second argument is the largest accepted result in bytes.
        reg.register("muton.compress", with_limit, move |args| {
            let fn_name = format!("muton.compress:{with_limit}");
            check_arity(&fn_name, args, 2)?;
            let limit = expect_int_arg(&fn_name, args, 1)?;
            if limit < 0 {
                return Err(RuntimeError::with_code(
                    "value.out_of_range",
                    format!("{fn_name}: the limit must not be negative, got {limit}"),
                ));
            }
            expand_arg(&fn_name, args, limit, expand)
        });
    }
}

fn expand_arg(
    fn_name: &str,
    args: &[Value],
    limit: i64,
    expand: fn(&[u8], u64) -> std::io::Result<Vec<u8>>,
) -> Result<Value, RuntimeError> {
    let data = expect_bytes_arg(fn_name, args, 0)?;
    // One byte more than allowed shows that the limit is exceeded.
    let out = expand(data, limit as u64 + 1).map_err(|e| invalid_format(fn_name, e))?;
    if out.len() as u64 > limit as u64 {
        return Err(RuntimeError::with_code(
            "value.out_of_range",
            format!("{fn_name}: the result is larger than {limit} bytes"),
        ));
    }
    Ok(Value::bytes(out))
}

fn gunzip(data: &[u8], most: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    // A gzip file may consist of several parts one after another.
    flate2::bufread::MultiGzDecoder::new(data).take(most).read_to_end(&mut out)?;
    Ok(out)
}

fn unzlib(data: &[u8], most: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    let mut reader = flate2::bufread::ZlibDecoder::new(data).take(most);
    reader.read_to_end(&mut out)?;
    if (out.len() as u64) < most && !reader.into_inner().into_inner().is_empty() {
        return Err(std::io::Error::other("extra data after the end"));
    }
    Ok(out)
}

/// `to_text` / `from_text`, the two halves that `std/muton/{toml,yaml}.mtn` build on.
fn register_tree_format(
    reg: &mut NativeRegistry,
    namespace: &'static str,
    parse: fn(&str) -> Result<JsonNode, String>,
    write: fn(&JsonNode) -> Result<String, String>,
) {
    let codec_error = move |msg: String| {
        if msg == TOO_DEEP {
            RuntimeError::from_codec(msg)
        } else {
            RuntimeError::with_code("value.invalid_format", format!("{namespace}: {msg}"))
        }
    };
    reg.register(namespace, "to_text", move |args| {
        let name = format!("{namespace}:to_text");
        check_arity(&name, args, 1)?;
        let node = parse(expect_str_arg(&name, args, 0)?).map_err(codec_error)?;
        check_depth(&node, 0).map_err(codec_error)?;
        check_object_floats(&node, false).map_err(codec_error)?;
        let mut entries = Vec::new();
        flatten_json_node("", &node, &mut entries);
        Ok(Value::str(serializer::encode_text(&entries)))
    });
    reg.register(namespace, "from_text", move |args| {
        let name = format!("{namespace}:from_text");
        check_arity(&name, args, 1)?;
        let entries = serializer::decode_text(expect_str_arg(&name, args, 0)?)
            .map_err(RuntimeError::from_codec)?;
        let node = entries_to_json_node(&entries).map_err(RuntimeError::from_codec)?;
        write(&node).map(Value::str).map_err(codec_error)
    });
}

fn check_depth(node: &JsonNode, depth: usize) -> Result<(), String> {
    if depth > MAX_VALUE_NESTING {
        return Err(TOO_DEEP.to_string());
    }
    match node {
        JsonNode::Array(items) => items.iter().try_for_each(|n| check_depth(n, depth + 1)),
        JsonNode::Object(map) => map.values().try_for_each(|n| check_depth(n, depth + 1)),
        JsonNode::Scalar(_) => Ok(()),
    }
}

/// An object inside an array is kept as JSON text, which has no infinity or NaN.
fn check_object_floats(node: &JsonNode, in_array: bool) -> Result<(), String> {
    match node {
        JsonNode::Scalar(Value::Float(f)) if in_array && !f.is_finite() => {
            Err(format!("'{f}' inside an array of objects cannot be represented"))
        }
        JsonNode::Scalar(_) => Ok(()),
        JsonNode::Array(items) => items.iter().try_for_each(|n| check_object_floats(n, true)),
        JsonNode::Object(map) => map.values().try_for_each(|n| check_object_floats(n, in_array)),
    }
}

fn is_null(s: &str) -> bool {
    s == JSON_NULL_SENTINEL
}

// --- CSV (RFC 4180) ---

fn register_csv(reg: &mut NativeRegistry) {
    // muton.csv:parse(text) -> array of rows, each an array of strings
    reg.register("muton.csv", "parse", |args| {
        check_arity("muton.csv:parse", args, 1)?;
        parse_csv(expect_str_arg("muton.csv:parse", args, 0)?, ',')
    });
    reg.register("muton.csv", "parse_with", |args| {
        check_arity("muton.csv:parse_with", args, 2)?;
        let text = expect_str_arg("muton.csv:parse_with", args, 0)?;
        parse_csv(text, delimiter_arg("muton.csv:parse_with", args)?)
    });
    // muton.csv:format(rows) -> string
    reg.register("muton.csv", "format", |args| {
        check_arity("muton.csv:format", args, 1)?;
        format_csv(&args[0], ',')
    });
    reg.register("muton.csv", "format_with", |args| {
        check_arity("muton.csv:format_with", args, 2)?;
        format_csv(&args[0], delimiter_arg("muton.csv:format_with", args)?)
    });
}

fn delimiter_arg(fn_name: &str, args: &[Value]) -> Result<char, RuntimeError> {
    let text = expect_str_arg(fn_name, args, 1)?;
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !matches!(c, '"' | '\n' | '\r') => Ok(c),
        _ => Err(RuntimeError::with_code(
            "value.out_of_range",
            format!("{fn_name}: the delimiter must be one character other than a quote or a line break, got {text:?}"),
        )),
    }
}

fn parse_csv(text: &str, delim: char) -> Result<Value, RuntimeError> {
    let error = |line: usize, msg: &str| {
        Err(RuntimeError::with_code(
            "value.invalid_format",
            format!("muton.csv: line {line}: {msg}"),
        ))
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut chars = text.chars().peekable();
    let mut rows = Vec::new();
    let mut line = 1;
    while chars.peek().is_some() {
        let mut row = Vec::new();
        loop {
            let mut field = String::new();
            if chars.next_if_eq(&'"').is_some() {
                let opened = line;
                loop {
                    match chars.next() {
                        Some('"') if chars.next_if_eq(&'"').is_some() => field.push('"'),
                        Some('"') => break,
                        Some(c) => {
                            line += usize::from(c == '\n');
                            field.push(c);
                        }
                        None => return error(opened, "a quoted field is not closed"),
                    }
                }
            } else {
                while let Some(c) = chars.next_if(|c| *c != delim && !matches!(c, '\n' | '\r')) {
                    if c == '"' {
                        return error(line, "a quote inside a field that does not start with one");
                    }
                    field.push(c);
                }
            }
            row.push(Value::str(field));
            match chars.next() {
                Some(c) if c == delim => continue,
                Some('\r') => {
                    chars.next_if_eq(&'\n');
                    line += 1;
                }
                Some('\n') => line += 1,
                None => {}
                Some(_) => return error(line, "text after a closing quote"),
            }
            break;
        }
        rows.push(Value::array(row));
    }
    Ok(Value::array(rows))
}

fn format_csv(rows: &Value, delim: char) -> Result<Value, RuntimeError> {
    let mismatch = |what: &str, got: &Value| {
        Err(RuntimeError::with_code(
            "type.mismatch",
            format!("muton.csv: {what}, got {got:?}"),
        ))
    };
    let Value::Array(rows) = rows else {
        return mismatch("expected an array of rows", rows);
    };
    let mut out = String::new();
    for row in rows.iter() {
        let Value::Array(fields) = row else {
            return mismatch("every row must be an array", row);
        };
        if fields.is_empty() {
            return mismatch("a row needs at least one field", row);
        }
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.push(delim);
            }
            let text = match field {
                Value::String(s) if !is_null(s) => visible_text(s).to_string(),
                Value::Int(_) | Value::Float(_) | Value::Bool(_) => field.to_string(),
                _ => return mismatch("a field must be a string, number or bool", field),
            };
            // A lone empty field would otherwise look like no row at all.
            let quote = text.contains([delim, '"', '\n', '\r'])
                || (text.is_empty() && fields.len() == 1)
                || (out.is_empty() && text.starts_with('\u{feff}'));
            if quote {
                out.push('"');
                out.push_str(&text.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(&text);
            }
        }
        out.push('\n');
    }
    Ok(Value::str(out))
}

// --- TOML ---

fn parse_toml(text: &str) -> Result<JsonNode, String> {
    fn convert(value: toml::Value) -> JsonNode {
        match value {
            toml::Value::String(s) => JsonNode::Scalar(Value::str(s)),
            toml::Value::Integer(n) => JsonNode::Scalar(Value::Int(n)),
            toml::Value::Float(f) => JsonNode::Scalar(Value::Float(f)),
            toml::Value::Boolean(b) => JsonNode::Scalar(Value::Bool(b)),
            // There is no date type; the text works with `muton.time:parse_iso`.
            toml::Value::Datetime(d) => JsonNode::Scalar(Value::str(d.to_string())),
            toml::Value::Array(items) => JsonNode::Array(items.into_iter().map(convert).collect()),
            toml::Value::Table(t) => {
                JsonNode::Object(t.into_iter().map(|(k, v)| (k, convert(v))).collect())
            }
        }
    }
    let table: toml::Table = toml::from_str(text).map_err(|e| {
        let line = e.span().map_or(1, |s| text[..s.start].matches('\n').count() + 1);
        format!("line {line}: {}", e.message())
    })?;
    Ok(convert(toml::Value::Table(table)))
}

fn write_toml(node: &JsonNode) -> Result<String, String> {
    fn convert(node: &JsonNode, depth: usize) -> Result<toml::Value, String> {
        // Deeper files could not be read back: TOML readers limit nesting, this one to 80.
        if depth > 80 {
            return Err("nesting is too deep for TOML (limit: 80 levels)".to_string());
        }
        Ok(match node {
            JsonNode::Scalar(Value::Int(n)) => toml::Value::Integer(*n),
            JsonNode::Scalar(Value::Float(f)) => toml::Value::Float(*f),
            JsonNode::Scalar(Value::Bool(b)) => toml::Value::Boolean(*b),
            JsonNode::Scalar(Value::String(s)) if !is_null(s) => toml::Value::String(s.to_string()),
            JsonNode::Scalar(_) => return Err("TOML has no null value".to_string()),
            JsonNode::Array(items) => toml::Value::Array(
                items.iter().map(|n| convert(n, depth + 1)).collect::<Result<_, _>>()?,
            ),
            JsonNode::Object(map) => toml::Value::Table(
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), convert(v, depth + 1)?)))
                    .collect::<Result<_, String>>()?,
            ),
        })
    }
    let value = convert(node, 0)?;
    if !value.is_table() {
        return Err("a TOML document must be an object with members".to_string());
    }
    toml::to_string(&value).map_err(|e| e.to_string())
}

// --- YAML 1.2 ---

/// Nodes one document may have once its aliases are expanded ("billion laughs" protection).
const MAX_YAML_NODES: usize = 1_000_000;

struct Anchored {
    node: JsonNode,
    size: usize,
}

enum Open {
    Seq(Vec<JsonNode>),
    Map {
        map: BTreeMap<String, JsonNode>,
        key: Option<String>,
        merges: Vec<JsonNode>,
        merging: bool,
    },
}

/// Builds the tree from parser events. `yaml_rust2::YamlLoader` is not used because it copies
/// aliases without a limit and keeps integers it cannot hold as text.
#[derive(Default)]
struct YamlTree {
    /// Open collections with their anchor id and the number of nodes inside.
    stack: Vec<(Open, usize, usize)>,
    anchors: HashMap<usize, Anchored>,
    root: Option<JsonNode>,
    documents: usize,
    nodes: usize,
    error: Option<String>,
}

impl YamlTree {
    fn add(&mut self, node: JsonNode, size: usize, plain_text: Option<&str>) -> Result<(), String> {
        self.nodes += size;
        if self.nodes > MAX_YAML_NODES {
            return Err(format!("more than {MAX_YAML_NODES} values after expanding aliases"));
        }
        let Some((open, _, count)) = self.stack.last_mut() else {
            self.root = Some(node);
            return Ok(());
        };
        *count += size;
        match open {
            Open::Seq(items) => items.push(node),
            Open::Map { map, key, merges, merging } => {
                if std::mem::take(merging) {
                    merges.push(node);
                } else if let Some(k) = key.take() {
                    map.insert(k, node);
                } else {
                    if plain_text == Some("<<") {
                        *merging = true;
                        return Ok(());
                    }
                    // `8080: web` has the key "8080": member names are always text.
                    let k = match (&node, plain_text) {
                        (_, Some(text)) => text.to_string(),
                        (JsonNode::Scalar(Value::String(s)), None) => s.to_string(),
                        (JsonNode::Scalar(v), None) => v.to_string(),
                        _ => return Err("a key must be a single value, not a list or a map".into()),
                    };
                    if map.contains_key(&k) {
                        return Err(format!("the key '{k}' appears twice"));
                    }
                    *key = Some(k);
                }
            }
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        let (open, anchor, count) = self.stack.pop().expect("collection end without a start");
        let node = match open {
            Open::Seq(items) => JsonNode::Array(items),
            Open::Map { mut map, merges, .. } => {
                for merged in merges {
                    let sources = match merged {
                        JsonNode::Array(items) => items,
                        other => vec![other],
                    };
                    for source in sources {
                        let JsonNode::Object(source) = source else {
                            return Err("'<<' needs a map or a list of maps".to_string());
                        };
                        for (k, v) in source {
                            map.entry(k).or_insert(v);
                        }
                    }
                }
                JsonNode::Object(map)
            }
        };
        // The nodes inside are counted already.
        let size = count + 1;
        self.nodes -= count;
        if let Some((_, _, outer)) = self.stack.last_mut() {
            debug_assert!(*outer <= self.nodes);
        }
        self.remember(anchor, &node, size);
        self.add(node, size, None)
    }

    fn remember(&mut self, anchor: usize, node: &JsonNode, size: usize) {
        if anchor > 0 {
            self.anchors.insert(anchor, Anchored { node: node.clone(), size });
        }
    }

    fn open(&mut self, open: Open, anchor: usize) -> Result<(), String> {
        if self.stack.len() >= MAX_VALUE_NESTING {
            return Err(TOO_DEEP.to_string());
        }
        self.stack.push((open, anchor, 0));
        Ok(())
    }

    fn handle(&mut self, ev: Event) -> Result<(), String> {
        match ev {
            Event::DocumentStart => {
                self.documents += 1;
                if self.documents > 1 {
                    return Err("more than one document ('---') in the text".to_string());
                }
            }
            Event::SequenceStart(anchor, tag) => {
                check_collection_tag(&tag, "seq")?;
                self.open(Open::Seq(Vec::new()), anchor)?;
            }
            Event::MappingStart(anchor, tag) => {
                check_collection_tag(&tag, "map")?;
                let map = Open::Map {
                    map: BTreeMap::new(),
                    key: None,
                    merges: Vec::new(),
                    merging: false,
                };
                self.open(map, anchor)?;
            }
            Event::SequenceEnd | Event::MappingEnd => self.close()?,
            Event::Scalar(text, style, anchor, tag) => {
                let plain = style == TScalarStyle::Plain && tag.is_none();
                let node = JsonNode::Scalar(resolve_scalar(&text, plain, tag.as_ref())?);
                self.remember(anchor, &node, 1);
                self.add(node, 1, plain.then_some(text.as_str()))?;
            }
            Event::Alias(id) => {
                let Some(target) = self.anchors.get(&id) else {
                    return Err("an alias refers to a value that contains it".to_string());
                };
                if self.nodes + target.size > MAX_YAML_NODES {
                    return Err(format!("more than {MAX_YAML_NODES} values after expanding aliases"));
                }
                let (node, size) = (target.node.clone(), target.size);
                self.add(node, size, None)?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl MarkedEventReceiver for YamlTree {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        if self.error.is_none() {
            if let Err(msg) = self.handle(ev) {
                self.error = Some(if msg == TOO_DEEP {
                    msg
                } else {
                    format!("line {}: {msg}", mark.line())
                });
            }
        }
    }
}

const YAML_CORE: &str = "tag:yaml.org,2002:";

fn check_collection_tag(tag: &Option<Tag>, expected: &str) -> Result<(), String> {
    match tag {
        None => Ok(()),
        Some(t) if t.handle == YAML_CORE && t.suffix == expected => Ok(()),
        Some(t) => Err(format!("the tag '{}{}' is not supported", t.handle, t.suffix)),
    }
}

fn resolve_scalar(text: &str, plain: bool, tag: Option<&Tag>) -> Result<Value, String> {
    if let Some(t) = tag {
        let core = t.handle == YAML_CORE;
        if core && t.suffix == "str" || t.handle.is_empty() && t.suffix == "!" {
            return Ok(Value::str(text));
        }
        let value = resolve_scalar(text, true, None)?;
        return match (t.suffix.as_str(), &value) {
            ("int", Value::Int(_)) | ("float", Value::Float(_)) | ("bool", Value::Bool(_)) if core => {
                Ok(value)
            }
            ("float", Value::Int(n)) if core => Ok(Value::Float(*n as f64)),
            ("null", Value::String(s)) if core && is_null(s) => Ok(value),
            _ => Err(format!("the tag '{}{}' does not fit '{text}' or is not supported", t.handle, t.suffix)),
        };
    }
    if !plain {
        return Ok(Value::str(text));
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return text
            .parse()
            .map(Value::Int)
            .map_err(|_| format!("the integer {text} is out of range"));
    }
    Ok(match Yaml::from_str(text) {
        Yaml::Integer(n) => Value::Int(n),
        Yaml::Boolean(b) => Value::Bool(b),
        Yaml::Null => Value::str(JSON_NULL_SENTINEL),
        real @ Yaml::Real(_) => match real.as_f64() {
            Some(f) => Value::Float(f),
            None => Value::str(text),
        },
        _ => Value::str(text),
    })
}

/// `Parser::load` recurses once per level and has no limit, so a deep text would abort the engine.
fn read_events(
    parser: &mut Parser<std::str::Chars<'_>>,
    tree: &mut YamlTree,
) -> Result<(), yaml_rust2::ScanError> {
    while tree.error.is_none() {
        let (event, mark) = parser.next_token()?;
        if event == Event::StreamEnd {
            break;
        }
        tree.on_event(event, mark);
    }
    Ok(())
}

fn parse_yaml(text: &str) -> Result<JsonNode, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut tree = YamlTree::default();
    let parsed = read_events(&mut Parser::new_from_str(text), &mut tree);
    if let Some(msg) = tree.error {
        return Err(msg);
    }
    parsed.map_err(|e| match e.info() {
        // The scanner counts `[` and `{` in a `u8`.
        "recursion limit exceeded" => "'[' and '{' are nested too deep (limit: 255 levels)".to_string(),
        info => format!("line {}: {info}", e.marker().line()),
    })?;
    tree.root.ok_or_else(|| "the text has no value".to_string())
}

fn write_yaml(node: &JsonNode) -> Result<String, String> {
    /// The emitter leaves some text that reads as a number (`0o17`) without quotes.
    /// `Yaml::Real` is written as it is, and such text holds nothing to escape.
    fn string(s: &str) -> Yaml {
        match resolve_scalar(s, true, None) {
            Ok(Value::String(read)) if *read == s => Yaml::String(s.to_string()),
            _ => Yaml::Real(format!("\"{s}\"")),
        }
    }
    fn convert(node: &JsonNode) -> Yaml {
        match node {
            JsonNode::Scalar(Value::Int(n)) => Yaml::Integer(*n),
            JsonNode::Scalar(Value::Float(f)) => Yaml::Real(if f.is_nan() {
                ".nan".to_string()
            } else if f.is_infinite() {
                if *f > 0.0 { ".inf" } else { "-.inf" }.to_string()
            } else {
                format!("{f:?}")
            }),
            JsonNode::Scalar(Value::Bool(b)) => Yaml::Boolean(*b),
            JsonNode::Scalar(Value::String(s)) if !is_null(s) => string(s),
            JsonNode::Scalar(_) => Yaml::Null,
            JsonNode::Array(items) => Yaml::Array(items.iter().map(convert).collect()),
            JsonNode::Object(map) => Yaml::Hash(
                map.iter().map(|(k, v)| (string(k), convert(v))).collect(),
            ),
        }
    }
    let mut out = String::new();
    YamlEmitter::new(&mut out).dump(&convert(node)).map_err(|e| e.to_string())?;
    let body = out.strip_prefix("---").unwrap_or(&out).trim_start_matches(['\n', ' ']);
    Ok(format!("{body}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(node: &JsonNode) -> String {
        let mut entries = Vec::new();
        flatten_json_node("", node, &mut entries);
        serializer::encode_text(&entries)
    }

    fn yaml_error(src: &str) -> String {
        match parse_yaml(src) {
            Ok(node) => panic!("{src:?} gave {}", text(&node)),
            Err(e) => e,
        }
    }

    #[test]
    fn csv_keeps_every_field() {
        let rows = Value::array(
            [vec!["a", "b,c", "say \"hi\""], vec![""], vec!["", "x\ny", "あ\r\n"], vec!["\u{feff}z"]]
                .into_iter()
                .map(|r| Value::array(r.into_iter().map(Value::str).collect()))
                .collect(),
        );
        for delim in [',', '\t', ';', '、'] {
            let Value::String(csv) = format_csv(&rows, delim).unwrap() else { unreachable!() };
            assert_eq!(parse_csv(&csv, delim).unwrap(), rows, "{csv:?}");
        }
        let crlf = parse_csv("\u{feff}a,b\r\n1,\r\n", ',').unwrap();
        assert_eq!(crlf.to_string(), "[[a, b], [1, ]]");
        assert_eq!(parse_csv("", ',').unwrap(), Value::array(vec![]));
        for (bad, line) in [("a\n\"b", "line 2"), ("a\"b", "line 1"), ("\"a\nb\"c", "line 2")] {
            let err = parse_csv(bad, ',').unwrap_err();
            assert_eq!(err.code, "value.invalid_format");
            assert!(err.message.contains(line), "{}", err.message);
        }
    }

    #[test]
    fn yaml_strings_survive_a_round_trip() {
        let strings = [
            "", " ", "~", "null", "true", "yes", "1", "1.0", "0x1F", "0o17", "1e3", ".inf", "-", "- a",
            "a: b", "a #b", "#a", "&a", "*a", "!a", "%a", "@a", "`a", "{", "[", "|", ">", "'", "\"",
            "a\nb", "a\n", "\na", " a\n b\n\n", "a\tb", "\u{7}", "\u{85}", "\u{2028}", "あ", "---", "...",
            "<<", "=", "+1", "-1", "_", "?", "? a", ":", "a:", "\\", "a\r\nb", "\u{feff}", "99999999999999999999",
            "2026-01-01", "1_000", "NaN", ".nan", "True", "NULL", "\u{1f600}", "\0",
        ];
        for s in strings {
            let scalar = || JsonNode::Scalar(Value::str(s));
            let node = JsonNode::Object(BTreeMap::from([
                ("v".to_string(), scalar()),
                (s.to_string(), JsonNode::Array(vec![scalar(), JsonNode::Array(vec![scalar()])])),
                ("o".to_string(), JsonNode::Array(vec![JsonNode::Object(BTreeMap::from([(s.to_string(), scalar())]))])),
            ]));
            let yaml = write_yaml(&node).unwrap();
            let back = parse_yaml(&yaml).unwrap_or_else(|e| panic!("{s:?}: {e}\n{yaml}"));
            assert_eq!(text(&back), text(&node), "{s:?}\n{yaml}");
            let toml = write_toml(&node).unwrap();
            let back = parse_toml(&toml).unwrap_or_else(|e| panic!("{s:?}: {e}\n{toml}"));
            assert_eq!(text(&back), text(&node), "{s:?}\n{toml}");
        }
    }

    #[test]
    fn numbers_keep_their_type() {
        for v in [
            Value::Int(i64::MAX), Value::Int(i64::MIN), Value::Float(1.0), Value::Float(-0.1),
            Value::Float(1e300), Value::Float(5e-324), Value::Float(f64::INFINITY), Value::Bool(false),
        ] {
            let node = JsonNode::Object(BTreeMap::from([("v".to_string(), JsonNode::Scalar(v.clone()))]));
            assert_eq!(text(&parse_yaml(&write_yaml(&node).unwrap()).unwrap()), text(&node), "{v:?}");
            assert_eq!(text(&parse_toml(&write_toml(&node).unwrap()).unwrap()), text(&node), "{v:?}");
        }
    }

    #[test]
    fn yaml_anchors_merges_and_tags() {
        let node = parse_yaml(
            "base: &b {a: 1, c: 2}\nx:\n  <<: *b\n  c: 3\ny: *b\n8080: web\nt: !!str 1\nf: !!float 1\n",
        )
        .unwrap();
        let text = text(&node);
        for line in ["x.a=i:1", "x.c=i:3", "y.c=i:2", "8080=s:\"web\"", "t=s:\"1\"", "f=f:1"] {
            assert!(text.contains(line), "{line} not in\n{text}");
        }
        assert!(yaml_error("a: 1\na: 2").contains("twice"));
        assert!(yaml_error("a: &x [*x]").contains("line 1"));
        assert!(yaml_error("[1, 2]: a").contains("key"));
        assert!(yaml_error("a: 99999999999999999999").contains("out of range"));
        assert!(yaml_error("a: 1\n---\nb: 2").contains("document"));
        assert!(yaml_error("a: !point 1").contains("tag"));
        assert!(yaml_error("").contains("no value"));
    }

    #[test]
    fn yaml_limits_expansion_and_nesting() {
        let mut bomb = String::from("a0: &a0 [x,x,x,x,x,x,x,x,x,x]\n");
        for i in 1..12 {
            let refs = vec![format!("*a{}", i - 1); 10].join(",");
            bomb.push_str(&format!("a{i}: &a{i} [{refs}]\n"));
        }
        assert!(yaml_error(&bomb).contains("expanding aliases"));
        assert_eq!(yaml_error(&format!("{}x", "- ".repeat(5_000))), TOO_DEEP);
        assert!(parse_yaml(&format!("{}x", "- ".repeat(900))).is_ok());
        assert!(yaml_error(&format!("{}{}", "[".repeat(300), "]".repeat(300))).contains("255"));
    }

    #[test]
    fn toml_reports_what_it_cannot_hold() {
        let null = JsonNode::Object(BTreeMap::from([(
            "a".to_string(),
            JsonNode::Scalar(Value::str(JSON_NULL_SENTINEL)),
        )]));
        assert!(write_toml(&null).unwrap_err().contains("null"));
        assert!(write_toml(&JsonNode::Array(vec![])).unwrap_err().contains("object"));
        let err = parse_toml("a = 1\nb = \n").err().unwrap();
        assert!(err.contains("line 2"), "{err}");
        let deep = format!("a = {}{}", "[".repeat(5_000), "]".repeat(5_000));
        assert!(parse_toml(&deep).is_err());
        let node = parse_toml("d = 1979-05-27T07:32:00Z\n[[p]]\nx = 1.0\n").unwrap();
        assert!(text(&node).contains("d=s:\"1979-05-27T07:32:00Z\""));
        assert!(write_toml(&entries_to_json_node(&serializer::decode_text(&text(&node)).unwrap()).unwrap())
            .unwrap()
            .contains("x = 1.0"));
    }
}

//! Built-in Rust native library registry (`muton.fs`, future `muton.memmap` / `muton.stdio`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::sync::Arc;

use crate::executor::RuntimeError;
use crate::serializer;
use crate::key_path::{decode_key, encode_key};
use crate::value::{MAX_VALUE_NESTING, TOO_DEEP, Value, visible_text};

pub type NativeFn = Arc<dyn Fn(&[Value]) -> Result<Value, RuntimeError> + Send + Sync>;

/// Registry of Rust built-in native functions addressable via `<namespace>:<name>(args...)`.
#[derive(Clone, Default)]
pub struct NativeRegistry {
    funcs: HashMap<(String, String), NativeFn>,
}

impl std::fmt::Debug for NativeRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeRegistry")
            .field("count", &self.funcs.len())
            .finish()
    }
}

impl NativeRegistry {
    pub fn with_builtins() -> Self {
        let mut reg = Self::default();
        register_fs_builtins(&mut reg);
        register_path_builtins(&mut reg);
        register_json_builtins(&mut reg);
        register_str_builtins(&mut reg);
        register_math_builtins(&mut reg);
        register_time_builtins(&mut reg);
        register_env_builtins(&mut reg);
        register_http_builtins(&mut reg);
        register_process_builtins(&mut reg);
        register_random_builtins(&mut reg);
        crate::codec::register_builtins(&mut reg);
        reg
    }

    pub fn register<F>(&mut self, namespace: impl Into<String>, name: impl Into<String>, f: F)
    where
        F: Fn(&[Value]) -> Result<Value, RuntimeError> + Send + Sync + 'static,
    {
        self.funcs
            .insert((namespace.into(), name.into()), Arc::new(f));
    }

    pub fn get(&self, namespace: &str, name: &str) -> Option<&NativeFn> {
        self.funcs.get(&(namespace.to_string(), name.to_string()))
    }
}

fn map_io_error(op: &str, path: &str, err: std::io::Error) -> RuntimeError {
    let code = match err.kind() {
        std::io::ErrorKind::NotFound => "io.not_found",
        std::io::ErrorKind::PermissionDenied => "io.permission_denied",
        std::io::ErrorKind::AlreadyExists => "io.already_exists",
        _ => "io.error",
    };
    RuntimeError::with_code(code, format!("{op}('{path}') failed: {err}"))
}

pub(crate) fn check_arity(fn_name: &str, args: &[Value], expected: usize) -> Result<(), RuntimeError> {
    if args.len() != expected {
        Err(RuntimeError::with_code(
            "call.arity_mismatch",
            format!("{fn_name} expects {expected} argument(s), got {}", args.len()),
        ))
    } else {
        Ok(())
    }
}

/// Follow symbolic links at `path` to the file they name, like a plain write does.
/// The final file does not have to exist.
fn resolve_link_target(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    const MAX_LINKS: usize = 40;
    let mut cur = path.to_path_buf();
    for _ in 0..=MAX_LINKS {
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&cur)?;
                // `join` keeps an absolute link target as is.
                cur = cur.parent().unwrap_or(std::path::Path::new("")).join(link);
            }
            Ok(_) => return Ok(cur),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(cur),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("too many levels of symbolic links"))
}

/// Give the temporary file the owner (where allowed) and permissions of the file it replaces.
fn copy_file_attributes(file: &fs::File, existing: &fs::Metadata) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
        let own = file.metadata()?;
        let mut mode = existing.mode() & 0o7777;
        if (own.uid(), own.gid()) != (existing.uid(), existing.gid())
            && fchown(file, Some(existing.uid()), Some(existing.gid())).is_err()
        {
            // Without the original owner, setuid/setgid would act for the wrong user.
            mode &= 0o777;
        }
        file.set_permissions(fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (file, existing);
        Ok(())
    }
}

fn write_atomic(path: &std::path::Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let target = resolve_link_target(path)?;
    let existing = match fs::metadata(&target) {
        Ok(meta) if !meta.is_file() => {
            return Err(std::io::Error::other("target is not a regular file"));
        }
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let file_name = target
        .file_name()
        .ok_or_else(|| std::io::Error::other("target has no valid file name"))?
        .to_string_lossy();
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.muton-tmp-{}-{seq}", std::process::id()));

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if existing.is_some() {
        // Never readable by others before the original permissions are applied.
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp_path)?;
    let written = (|| {
        file.write_all(content)?;
        if let Some(meta) = &existing {
            copy_file_attributes(&file, meta)?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return written;
    }

    // Record the rename itself on disk, where directories can be synced.
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        use std::io::ErrorKind;
        match dir.sync_all() {
            Err(e) if !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => {
                return Err(e);
            }
            _ => {}
        }
    }
    Ok(())
}

fn register_fs_builtins(reg: &mut NativeRegistry) {
    // muton.fs:exists(path) -> bool
    reg.register("muton.fs", "exists", |args| {
        check_arity("muton.fs:exists", args, 1)?;
        let path = expect_str_arg("muton.fs:exists", args, 0)?;
        Ok(Value::Bool(std::path::Path::new(path).exists()))
    });

    // muton.fs:is_file(path) -> bool
    reg.register("muton.fs", "is_file", |args| {
        check_arity("muton.fs:is_file", args, 1)?;
        let path = expect_str_arg("muton.fs:is_file", args, 0)?;
        Ok(Value::Bool(std::path::Path::new(path).is_file()))
    });

    // muton.fs:is_dir(path) -> bool
    reg.register("muton.fs", "is_dir", |args| {
        check_arity("muton.fs:is_dir", args, 1)?;
        let path = expect_str_arg("muton.fs:is_dir", args, 0)?;
        Ok(Value::Bool(std::path::Path::new(path).is_dir()))
    });

    // muton.fs:read(path) -> string
    reg.register("muton.fs", "read", |args| {
        check_arity("muton.fs:read", args, 1)?;
        let path = expect_str_arg("muton.fs:read", args, 0)?;
        let content = fs::read_to_string(path).map_err(|e| map_io_error("muton.fs:read", path, e))?;
        Ok(Value::str(content))
    });

    // muton.fs:read_bytes(path) -> byte[]
    reg.register("muton.fs", "read_bytes", |args| {
        check_arity("muton.fs:read_bytes", args, 1)?;
        let path = expect_str_arg("muton.fs:read_bytes", args, 0)?;
        fs::read(path)
            .map(Value::bytes)
            .map_err(|e| map_io_error("muton.fs:read_bytes", path, e))
    });

    // muton.fs:write(path, content) -> bool (`content` is a string or byte[], here and below)
    reg.register("muton.fs", "write", |args| {
        check_arity("muton.fs:write", args, 2)?;
        let path = expect_str_arg("muton.fs:write", args, 0)?;
        let content = expect_content_arg("muton.fs:write", args, 1)?;
        fs::write(path, content).map_err(|e| map_io_error("muton.fs:write", path, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:append(path, content) -> bool
    // One write in append mode, so lines added by several processes do not overwrite each other.
    reg.register("muton.fs", "append", |args| {
        use std::io::Write;
        check_arity("muton.fs:append", args, 2)?;
        let path = expect_str_arg("muton.fs:append", args, 0)?;
        let content = expect_content_arg("muton.fs:append", args, 1)?;
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .and_then(|mut f| f.write_all(content))
            .map_err(|e| map_io_error("muton.fs:append", path, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:size(path) -> integer (bytes)
    reg.register("muton.fs", "size", |args| {
        check_arity("muton.fs:size", args, 1)?;
        let path = expect_str_arg("muton.fs:size", args, 0)?;
        let meta = fs::metadata(path).map_err(|e| map_io_error("muton.fs:size", path, e))?;
        if !meta.is_file() {
            return Err(RuntimeError::with_code(
                "io.error",
                format!("muton.fs:size('{path}') failed: not a regular file"),
            ));
        }
        Ok(Value::Int(meta.len() as i64))
    });

    // muton.fs:modified(path) -> integer (Unix seconds, like `muton.time:now`)
    reg.register("muton.fs", "modified", |args| {
        check_arity("muton.fs:modified", args, 1)?;
        let path = expect_str_arg("muton.fs:modified", args, 0)?;
        let time = fs::metadata(path)
            .and_then(|m| m.modified())
            .map_err(|e| map_io_error("muton.fs:modified", path, e))?;
        let secs = match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            // Before 1970: round towards the past, like the times after it.
            Err(e) => {
                let d = e.duration();
                -(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0)
            }
        };
        Ok(Value::Int(secs))
    });

    // muton.fs:write_atomic(path, content) -> bool
    // Writes to a sibling temporary file, fsyncs, then atomically renames over `path`.
    // An existing file keeps its permissions, and a symbolic link stays a link (its target is replaced).
    reg.register("muton.fs", "write_atomic", |args| {
        check_arity("muton.fs:write_atomic", args, 2)?;
        let path = expect_str_arg("muton.fs:write_atomic", args, 0)?;
        let content = expect_content_arg("muton.fs:write_atomic", args, 1)?;
        write_atomic(std::path::Path::new(path), content)
            .map_err(|e| map_io_error("muton.fs:write_atomic", path, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:rename(from, to) -> bool
    reg.register("muton.fs", "rename", |args| {
        check_arity("muton.fs:rename", args, 2)?;
        let from = expect_str_arg("muton.fs:rename", args, 0)?;
        let to = expect_str_arg("muton.fs:rename", args, 1)?;
        fs::rename(from, to).map_err(|e| map_io_error("muton.fs:rename", from, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:remove(path) -> bool
    reg.register("muton.fs", "remove", |args| {
        check_arity("muton.fs:remove", args, 1)?;
        let path = expect_str_arg("muton.fs:remove", args, 0)?;
        fs::remove_file(path).map_err(|e| map_io_error("muton.fs:remove", path, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:remove_dir_all(path) -> bool
    reg.register("muton.fs", "remove_dir_all", |args| {
        check_arity("muton.fs:remove_dir_all", args, 1)?;
        let path = expect_str_arg("muton.fs:remove_dir_all", args, 0)?;
        fs::remove_dir_all(path).map_err(|e| map_io_error("muton.fs:remove_dir_all", path, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:mkdir_all(path) -> bool
    reg.register("muton.fs", "mkdir_all", |args| {
        check_arity("muton.fs:mkdir_all", args, 1)?;
        let path = expect_str_arg("muton.fs:mkdir_all", args, 0)?;
        fs::create_dir_all(path).map_err(|e| map_io_error("muton.fs:mkdir_all", path, e))?;
        Ok(Value::Bool(true))
    });

    // muton.fs:list_dir(path) -> array (sorted entry names)
    reg.register("muton.fs", "list_dir", |args| {
        check_arity("muton.fs:list_dir", args, 1)?;
        let path = expect_str_arg("muton.fs:list_dir", args, 0)?;
        let iter = fs::read_dir(path).map_err(|e| map_io_error("muton.fs:list_dir", path, e))?;
        let mut names = Vec::new();
        for entry in iter {
            let entry = entry.map_err(|e| map_io_error("muton.fs:list_dir", path, e))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(Value::array(names.into_iter().map(Value::str).collect()))
    });
}

fn normalize_path_lexical(raw: &str) -> String {
    use std::path::{Component, Path, PathBuf};
    let mut out = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = out.components().next_back() {
                    match last {
                        Component::Normal(_) => {
                            out.pop();
                        }
                        Component::RootDir | Component::Prefix(_) => {}
                        Component::ParentDir | Component::CurDir => out.push(comp.as_os_str()),
                    }
                } else {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        ".".to_string()
    } else {
        out.to_string_lossy().into_owned()
    }
}

fn register_path_builtins(reg: &mut NativeRegistry) {
    // muton.path:join(base, child) -> string
    reg.register("muton.path", "join", |args| {
        check_arity("muton.path:join", args, 2)?;
        let base = expect_str_arg("muton.path:join", args, 0)?;
        let child = expect_str_arg("muton.path:join", args, 1)?;
        let joined = std::path::Path::new(base).join(child);
        Ok(Value::str(joined.to_string_lossy().into_owned()))
    });

    // muton.path:join_all(parts_array) -> string
    reg.register("muton.path", "join_all", |args| {
        check_arity("muton.path:join_all", args, 1)?;
        let items = match &args[0] {
            v @ (Value::Array(_) | Value::Bytes(_)) => v.elements().unwrap_or_default(),
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.path:join_all: argument 1 must be array, got {other:?}"),
                ));
            }
        };
        let mut out = std::path::PathBuf::new();
        for (i, item) in items.iter().enumerate() {
            match item {
                Value::String(s) => out.push(visible_text(s)),
                other => {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        format!(
                            "muton.path:join_all: element {i} must be string, got {other:?}"
                        ),
                    ));
                }
            }
        }
        Ok(Value::str(out.to_string_lossy().into_owned()))
    });

    // muton.path:parent(path) -> string ("" if none)
    reg.register("muton.path", "parent", |args| {
        check_arity("muton.path:parent", args, 1)?;
        let p = expect_str_arg("muton.path:parent", args, 0)?;
        let res = std::path::Path::new(p)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Value::str(res))
    });

    // muton.path:file_name(path) -> string ("" if none)
    reg.register("muton.path", "file_name", |args| {
        check_arity("muton.path:file_name", args, 1)?;
        let p = expect_str_arg("muton.path:file_name", args, 0)?;
        let res = std::path::Path::new(p)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Value::str(res))
    });

    // muton.path:stem(path) -> string ("" if none)
    reg.register("muton.path", "stem", |args| {
        check_arity("muton.path:stem", args, 1)?;
        let p = expect_str_arg("muton.path:stem", args, 0)?;
        let res = std::path::Path::new(p)
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Value::str(res))
    });

    // muton.path:extension(path) -> string ("" if none)
    reg.register("muton.path", "extension", |args| {
        check_arity("muton.path:extension", args, 1)?;
        let p = expect_str_arg("muton.path:extension", args, 0)?;
        let res = std::path::Path::new(p)
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Value::str(res))
    });

    // muton.path:is_abs(path) -> bool
    reg.register("muton.path", "is_abs", |args| {
        check_arity("muton.path:is_abs", args, 1)?;
        let p = expect_str_arg("muton.path:is_abs", args, 0)?;
        Ok(Value::Bool(std::path::Path::new(p).is_absolute()))
    });

    // muton.path:normalize(path) -> string
    reg.register("muton.path", "normalize", |args| {
        check_arity("muton.path:normalize", args, 1)?;
        let p = expect_str_arg("muton.path:normalize", args, 0)?;
        Ok(Value::str(normalize_path_lexical(p)))
    });
}

/// What a file is filled with: text (as UTF-8) or bytes.
fn expect_content_arg<'a>(
    fn_name: &str,
    args: &'a [Value],
    idx: usize,
) -> Result<&'a [u8], RuntimeError> {
    match args.get(idx) {
        Some(Value::Bytes(bytes)) => Ok(bytes),
        Some(Value::String(s)) => Ok(visible_text(s).as_bytes()),
        other => Err(RuntimeError::with_code(
            "type.mismatch",
            format!("{fn_name}: argument {} must be string or byte[], got {other:?}", idx + 1),
        )),
    }
}

pub(crate) fn expect_str_arg<'a>(
    fn_name: &str,
    args: &'a [Value],
    idx: usize,
) -> Result<&'a str, RuntimeError> {
    match args.get(idx) {
        Some(Value::String(s)) => Ok(visible_text(s)),
        Some(other) => Err(RuntimeError::with_code(
            "type.mismatch",
            format!(
                "{fn_name}: argument {} must be string, got {other:?}",
                idx + 1
            ),
        )),
        None => Err(RuntimeError::with_code(
            "call.arity_mismatch",
            format!("{fn_name}: missing argument {}", idx + 1),
        )),
    }
}

// ----------------------------------------------------------------------------
// Built-in `muton.json` native codec (bridged by `std/muton/json.mtn`)
// ----------------------------------------------------------------------------

/// Isolated sentinel representing JSON `null` within `muton.json` (ADR-011).
pub const JSON_NULL_SENTINEL: &str = "\u{0000}muton.json.NULL";

/// Isolated sentinel prefix representing nested JSON objects stored inside arrays
/// (and empty JSON objects `{}`) within `muton.json` without changing core `Value` / ABI
/// (ADR-011 / ADR-021 / KNOWN_ISSUES #29).
pub const JSON_OBJ_SENTINEL_PREFIX: &str = "\u{0000}muton.json.OBJ:";

fn register_json_builtins(reg: &mut NativeRegistry) {
    // muton.json:NULL -> isolated JSON null sentinel
    reg.register("muton.json", "NULL", |_args| {
        Ok(Value::str(JSON_NULL_SENTINEL.to_string()))
    });

    // muton.json:is_null(val) -> bool
    reg.register("muton.json", "is_null", |args| {
        let is_null = matches!(args.first(), Some(Value::String(s)) if s.as_str() == JSON_NULL_SENTINEL);
        Ok(Value::Bool(is_null))
    });

    // muton.json:or_else(val, fallback) -> val (or fallback if val is muton.json.NULL)
    reg.register("muton.json", "or_else", |args| {
        let val = args.first().ok_or_else(|| {
            RuntimeError::with_code(
                "call.arity_mismatch",
                "muton.json:or_else requires 2 arguments (val, fallback)",
            )
        })?;
        let fallback = args.get(1).ok_or_else(|| {
            RuntimeError::with_code(
                "call.arity_mismatch",
                "muton.json:or_else requires 2 arguments (val, fallback)",
            )
        })?;
        if matches!(val, Value::String(s) if s.as_str() == JSON_NULL_SENTINEL) {
            Ok(fallback.clone())
        } else {
            Ok(val.clone())
        }
    });

    // muton.json:from_text(serialized_text) -> json_string
    reg.register("muton.json", "from_text", |args| {
        let text = expect_str_arg("muton.json:from_text", args, 0)?;
        let entries = serializer::decode_text(text).map_err(RuntimeError::from_codec)?;
        let json_node = entries_to_json_node(&entries).map_err(RuntimeError::from_codec)?;
        let mut out = String::new();
        json_node.write_to(&mut out);
        Ok(Value::str(out))
    });

    // muton.json:to_text(json_string) -> serialized_text (`MUTON_TEXT_V1`)
    reg.register("muton.json", "to_text", |args| {
        let json_str = expect_str_arg("muton.json:to_text", args, 0)?;
        let node = parse_json_node(json_str).map_err(RuntimeError::from_codec)?;
        let mut entries = Vec::new();
        flatten_json_node("", &node, &mut entries);
        Ok(Value::str(serializer::encode_json_text(&entries)))
    });
}

#[derive(Clone)]
pub(crate) enum JsonNode {
    Scalar(Value),
    Array(Vec<JsonNode>),
    Object(BTreeMap<String, JsonNode>),
}

impl JsonNode {
    fn from_value(v: &Value) -> Self {
        match v {
            Value::Byte(b) => JsonNode::Scalar(Value::Int(i64::from(*b))),
            Value::Bytes(items) => JsonNode::Array(
                items.iter().map(|b| JsonNode::Scalar(Value::Int(i64::from(*b)))).collect(),
            ),
            Value::Array(items) => {
                JsonNode::Array(items.iter().map(JsonNode::from_value).collect())
            }
            Value::String(s) => {
                if let Some(raw_json) = s.strip_prefix(JSON_OBJ_SENTINEL_PREFIX) {
                    if let Ok(node @ JsonNode::Object(_)) = parse_json_node(raw_json) {
                        return node;
                    }
                }
                JsonNode::Scalar(v.clone())
            }
            other => JsonNode::Scalar(other.clone()),
        }
    }

    /// JSON text of this node.
    fn write_to(&self, out: &mut String) {
        self.write_json(out, false);
    }

    /// `keep_float` writes `1.0` as `1.0`, not `1`, for text that is read back into values.
    fn write_json(&self, out: &mut String, keep_float: bool) {
        match self {
            JsonNode::Scalar(Value::Void) => out.push_str("null"),
            JsonNode::Scalar(Value::String(s)) if s.as_str() == JSON_NULL_SENTINEL => out.push_str("null"),
            JsonNode::Scalar(Value::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
            JsonNode::Scalar(Value::Int(n)) => out.push_str(&n.to_string()),
            JsonNode::Scalar(Value::Float(f)) => {
                if f.is_finite() && keep_float {
                    out.push_str(&format!("{f:?}"));
                } else if f.is_finite() {
                    out.push_str(&f.to_string());
                } else {
                    out.push_str("null");
                }
            }
            JsonNode::Scalar(Value::String(s)) => write_json_string(s, out),
            JsonNode::Scalar(v @ (Value::Byte(_) | Value::Bytes(_))) => {
                JsonNode::from_value(v).write_json(out, keep_float)
            }
            JsonNode::Scalar(Value::Array(items)) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    JsonNode::from_value(item).write_json(out, keep_float);
                }
                out.push(']');
            }
            JsonNode::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out, keep_float);
                }
                out.push(']');
            }
            JsonNode::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(k, out);
                    out.push(':');
                    v.write_json(out, keep_float);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub(crate) fn entries_to_json_node(entries: &[(String, Value)]) -> Result<JsonNode, String> {
    if entries.len() == 1 && entries[0].0 == "." {
        return Ok(JsonNode::from_value(&entries[0].1));
    }
    let mut root = BTreeMap::new();
    for (rel, val) in entries {
        if rel == "." {
            continue;
        }
        let segments: Vec<&str> = rel.split('.').collect();
        if segments.len() > MAX_VALUE_NESTING {
            return Err(TOO_DEEP.to_string());
        }
        insert_nested(&mut root, &segments, JsonNode::from_value(val));
    }
    Ok(JsonNode::Object(root))
}

fn insert_nested(map: &mut BTreeMap<String, JsonNode>, segments: &[&str], val: JsonNode) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    if rest.is_empty() {
        map.insert(decode_key(first).into_owned(), val);
    } else {
        let entry = map
            .entry(decode_key(first).into_owned())
            .or_insert_with(|| JsonNode::Object(BTreeMap::new()));
        if !matches!(entry, JsonNode::Object(_)) {
            *entry = JsonNode::Object(BTreeMap::new());
        }
        if let JsonNode::Object(child_map) = entry {
            insert_nested(child_map, rest, val);
        }
    }
}

pub(crate) fn flatten_json_node(prefix: &str, node: &JsonNode, out: &mut Vec<(String, Value)>) {
    match node {
        JsonNode::Object(map) => {
            if map.is_empty() {
                let key = if prefix.is_empty() { "." } else { prefix };
                out.push((
                    key.to_string(),
                    Value::str(format!("{JSON_OBJ_SENTINEL_PREFIX}{{}}")),
                ));
            } else {
                for (k, v) in map {
                    let seg = encode_key(k);
                    let next = if prefix.is_empty() {
                        seg.into_owned()
                    } else {
                        format!("{prefix}.{seg}")
                    };
                    flatten_json_node(&next, v, out);
                }
            }
        }
        JsonNode::Array(items) => {
            let key = if prefix.is_empty() { "." } else { prefix };
            let vals = items.iter().map(json_node_to_value).collect::<Vec<_>>();
            out.push((key.to_string(), Value::array(vals)));
        }
        JsonNode::Scalar(v) => {
            let key = if prefix.is_empty() { "." } else { prefix };
            out.push((key.to_string(), v.clone()));
        }
    }
}

fn json_node_to_value(node: &JsonNode) -> Value {
    match node {
        JsonNode::Scalar(v) => v.clone(),
        JsonNode::Array(items) => Value::array(items.iter().map(json_node_to_value).collect()),
        JsonNode::Object(_) => {
            let mut s = String::from(JSON_OBJ_SENTINEL_PREFIX);
            node.write_json(&mut s, true);
            Value::str(s)
        }
    }
}

fn parse_json_node(input: &str) -> Result<JsonNode, String> {
    let mut p = JsonParser {
        text: input,
        bytes: input.as_bytes(),
        pos: 0,
        depth: 0,
    };
    p.skip_ws();
    let val = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(format!("invalid JSON: unexpected trailing chars at byte {}", p.pos));
    }
    Ok(val)
}

struct JsonParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonNode, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.expect_lit(
                b"null",
                JsonNode::Scalar(Value::str(JSON_NULL_SENTINEL.to_string())),
            ),
            Some(b't') => self.expect_lit(b"true", JsonNode::Scalar(Value::Bool(true))),
            Some(b'f') => self.expect_lit(b"false", JsonNode::Scalar(Value::Bool(false))),
            Some(b'"') => self.parse_string().map(|s| JsonNode::Scalar(Value::str(s))),
            Some(open @ (b'[' | b'{')) => {
                self.depth += 1;
                if self.depth > MAX_VALUE_NESTING {
                    return Err(TOO_DEEP.to_string());
                }
                let node = if open == b'[' { self.parse_array() } else { self.parse_object() };
                self.depth -= 1;
                node
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(c) => Err(format!("invalid JSON: unexpected '{}' at byte {}", c as char, self.pos)),
            None => Err("invalid JSON: unexpected EOF".to_string()),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], node: JsonNode) -> Result<JsonNode, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(node)
        } else {
            Err(format!("invalid JSON literal at byte {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| "invalid JSON: unterminated escape".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'u' => {
                        let mut code = self.parse_hex4()?;
                        // Characters above U+FFFF are written as two escapes (RFC 8259, 7).
                        if (0xD800..0xDC00).contains(&code)
                            && self.bytes[self.pos..].starts_with(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..0xE000).contains(&low) {
                                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            }
                        }
                        out.push(char::from_u32(code).ok_or_else(|| {
                            format!("invalid JSON: unpaired surrogate \\u{code:04x}")
                        })?);
                    }
                    other => return Err(format!("invalid JSON: bad escape \\{}", other as char)),
                }
            } else {
                let rest = &self.text[self.pos..];
                let run = rest.find(['"', '\\']).unwrap_or(rest.len());
                out.push_str(&rest[..run]);
                self.pos += run;
            }
        }
        Err("invalid JSON: unterminated string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        let hex = self
            .text
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "invalid JSON: truncated \\u escape".to_string())?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid JSON: bad \\u escape '{hex}'"));
        }
        self.pos += 4;
        u32::from_str_radix(hex, 16).map_err(|e| e.to_string())
    }

    fn parse_number(&mut self) -> Result<JsonNode, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        if is_float {
            slice
                .parse::<f64>()
                .map(|f| JsonNode::Scalar(Value::Float(f)))
                .map_err(|e| format!("invalid JSON float '{slice}': {e}"))
        } else {
            slice
                .parse::<i64>()
                .map(|n| JsonNode::Scalar(Value::Int(n)))
                .map_err(|e| format!("invalid JSON int '{slice}': {e}"))
        }
    }

    fn parse_array(&mut self) -> Result<JsonNode, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonNode::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonNode::Array(items));
                }
                _ => return Err(format!("invalid JSON: expected ',' or ']' at byte {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonNode, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonNode::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("invalid JSON: expected string key at byte {}", self.pos));
            }
            let k = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("invalid JSON: expected ':' at byte {}", self.pos));
            }
            self.pos += 1;
            let v = self.parse_value()?;
            map.insert(k, v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonNode::Object(map));
                }
                _ => return Err(format!("invalid JSON: expected ',' or '}}' at byte {}", self.pos)),
            }
        }
    }
}

// ----------------------------------------------------------------------------
// Built-in `muton.str` high-performance native library (backed by `muton-str`)
// ----------------------------------------------------------------------------

fn register_str_builtins(reg: &mut NativeRegistry) {
    // Constant: muton.str:EOF -> "" (ADR-011 stream EOF sentinel)
    reg.register("muton.str", "EOF", |_args| Ok(Value::str(String::new())));

    // 1-arg (text):
    reg.register("muton.str", "trim", |args| {
        let s = expect_str_arg("muton.str:trim", args, 0)?;
        Ok(Value::str(muton_str::trim(s)))
    });
    reg.register("muton.str", "upper", |args| {
        let s = expect_str_arg("muton.str:upper", args, 0)?;
        Ok(Value::str(muton_str::upper(s)))
    });
    reg.register("muton.str", "lower", |args| {
        let s = expect_str_arg("muton.str:lower", args, 0)?;
        Ok(Value::str(muton_str::lower(s)))
    });
    reg.register("muton.str", "len", |args| {
        let s = expect_str_arg("muton.str:len", args, 0)?;
        Ok(Value::Int(muton_str::char_len(s)))
    });
    reg.register("muton.str", "lines", |args| {
        let s = expect_str_arg("muton.str:lines", args, 0)?;
        Ok(Value::array(
            muton_str::lines(s).into_iter().map(Value::str).collect(),
        ))
    });

    // 2-arg (target, pattern_or_delim) — thread-first for `target >> muton.str:fn(arg)`
    reg.register("muton.str", "split", |args| {
        let s = expect_str_arg("muton.str:split", args, 0)?;
        let delim = expect_str_arg("muton.str:split", args, 1)?;
        Ok(Value::array(
            muton_str::split(delim, s)
                .into_iter()
                .map(Value::str)
                .collect(),
        ))
    });
    reg.register("muton.str", "join", |args| {
        let items = match args.first() {
            Some(v @ (Value::Array(_) | Value::Bytes(_))) => v
                .elements()
                .unwrap_or_default()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            Some(other) => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.str:join: argument 1 must be array, got {other:?}"),
                ))
            }
            None => {
                return Err(RuntimeError::with_code(
                    "call.arity_mismatch",
                    "muton.str:join: missing argument 1",
                ))
            }
        };
        let delim = expect_str_arg("muton.str:join", args, 1)?;
        Ok(Value::str(muton_str::join(delim, &items)))
    });
    reg.register("muton.str", "contains", |args| {
        let haystack = expect_str_arg("muton.str:contains", args, 0)?;
        let needle = expect_str_arg("muton.str:contains", args, 1)?;
        Ok(Value::Bool(muton_str::contains(needle, haystack)))
    });
    reg.register("muton.str", "starts_with", |args| {
        let s = expect_str_arg("muton.str:starts_with", args, 0)?;
        let prefix = expect_str_arg("muton.str:starts_with", args, 1)?;
        Ok(Value::Bool(muton_str::starts_with(prefix, s)))
    });
    reg.register("muton.str", "ends_with", |args| {
        let s = expect_str_arg("muton.str:ends_with", args, 0)?;
        let suffix = expect_str_arg("muton.str:ends_with", args, 1)?;
        Ok(Value::Bool(muton_str::ends_with(suffix, s)))
    });
    reg.register("muton.str", "match", |args| {
        let s = expect_str_arg("muton.str:match", args, 0)?;
        let pat = expect_str_arg("muton.str:match", args, 1)?;
        muton_str::is_match(pat, s)
            .map(Value::Bool)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.str", "split_re", |args| {
        let s = expect_str_arg("muton.str:split_re", args, 0)?;
        let pat = expect_str_arg("muton.str:split_re", args, 1)?;
        muton_str::split_re(pat, s)
            .map(|v| Value::array(v.into_iter().map(Value::str).collect()))
            .map_err(RuntimeError::new)
    });
    reg.register("muton.str", "find_all", |args| {
        let s = expect_str_arg("muton.str:find_all", args, 0)?;
        let pat = expect_str_arg("muton.str:find_all", args, 1)?;
        muton_str::find_all(pat, s)
            .map(|v| Value::array(v.into_iter().map(Value::str).collect()))
            .map_err(RuntimeError::new)
    });
    reg.register("muton.str", "captures", |args| {
        let s = expect_str_arg("muton.str:captures", args, 0)?;
        let pat = expect_str_arg("muton.str:captures", args, 1)?;
        muton_str::captures(pat, s)
            .map(|v| Value::array(v.into_iter().map(Value::str).collect()))
            .map_err(RuntimeError::new)
    });

    // 3-arg (target, from/pattern, to/replacement) — thread-first for `target >> muton.str:replace(a, b)`
    reg.register("muton.str", "replace", |args| {
        let s = expect_str_arg("muton.str:replace", args, 0)?;
        let from = expect_str_arg("muton.str:replace", args, 1)?;
        let to = expect_str_arg("muton.str:replace", args, 2)?;
        Ok(Value::str(muton_str::replace(from, to, s)))
    });
    reg.register("muton.str", "replace_re", |args| {
        let s = expect_str_arg("muton.str:replace_re", args, 0)?;
        let pat = expect_str_arg("muton.str:replace_re", args, 1)?;
        let rep = expect_str_arg("muton.str:replace_re", args, 2)?;
        muton_str::replace_re(pat, rep, s)
            .map(Value::str)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.str", "slice", |args| {
        let s = expect_str_arg("muton.str:slice", args, 0)?;
        let start = match args.get(1) {
            Some(Value::Int(n)) => *n,
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.str:slice: argument 2 must be integer, got {other:?}"),
                ))
            }
        };
        let end = match args.get(2) {
            Some(Value::Int(n)) => *n,
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.str:slice: argument 3 must be integer, got {other:?}"),
                ))
            }
        };
        Ok(Value::str(muton_str::slice(start, end, s)))
    });

    // Formatting (ADR-021): array-first fixed-arity `format(args_array, template)`
    reg.register("muton.str", "pad_left", |args| {
        if args.len() != 3 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!("muton.str:pad_left expects 3 arguments, got {}", args.len()),
            ));
        }
        let s = expect_str_arg("muton.str:pad_left", args, 0)?;
        let width = match args.get(1) {
            Some(Value::Int(n)) => *n,
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.str:pad_left: argument 2 must be integer, got {other:?}"),
                ))
            }
        };
        let fill = expect_str_arg("muton.str:pad_left", args, 2)?;
        muton_str::pad_left(s, width, fill)
            .map(Value::str)
            .map_err(|e| RuntimeError::with_code("type.mismatch", e))
    });
    reg.register("muton.str", "pad_right", |args| {
        if args.len() != 3 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!("muton.str:pad_right expects 3 arguments, got {}", args.len()),
            ));
        }
        let s = expect_str_arg("muton.str:pad_right", args, 0)?;
        let width = match args.get(1) {
            Some(Value::Int(n)) => *n,
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.str:pad_right: argument 2 must be integer, got {other:?}"),
                ))
            }
        };
        let fill = expect_str_arg("muton.str:pad_right", args, 2)?;
        muton_str::pad_right(s, width, fill)
            .map(Value::str)
            .map_err(|e| RuntimeError::with_code("type.mismatch", e))
    });
    reg.register("muton.str", "format_num", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!("muton.str:format_num expects 2 arguments, got {}", args.len()),
            ));
        }
        let spec = expect_str_arg("muton.str:format_num", args, 1)?;
        format_value_with_spec(&args[0], spec).map(Value::str)
    });
    reg.register("muton.str", "format", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!("muton.str:format expects 2 arguments (args_array, template), got {}", args.len()),
            ));
        }
        let items = match &args[0] {
            v @ (Value::Array(_) | Value::Bytes(_)) => v.elements().unwrap_or_default(),
            other => {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    format!("muton.str:format: argument 1 must be array, got {other:?}"),
                ))
            }
        };
        let template = expect_str_arg("muton.str:format", args, 1)?;
        format_template(&items, template).map(Value::str)
    });
}

fn format_value_with_spec(val: &Value, spec: &str) -> Result<String, RuntimeError> {
    if spec.is_empty() {
        return Ok(val.to_string());
    }
    match val {
        Value::Int(n) => {
            if spec.contains('.') || spec.ends_with('f') || spec.ends_with('e') || spec.ends_with('E') {
                muton_str::format_float(*n as f64, spec)
                    .map_err(|e| RuntimeError::with_code("type.mismatch", e))
            } else {
                muton_str::format_int(*n, spec)
                    .map_err(|e| RuntimeError::with_code("type.mismatch", e))
            }
        }
        Value::Float(f) => muton_str::format_float(*f, spec)
            .map_err(|e| RuntimeError::with_code("type.mismatch", e)),
        other => Err(RuntimeError::with_code(
            "type.mismatch",
            format!("format specifier ':{spec}' requires numeric value, got {other:?}"),
        )),
    }
}

fn format_template(items: &[Value], template: &str) -> Result<String, RuntimeError> {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    let mut auto_idx: usize = 0;
    let mut mode: Option<bool> = None; // Some(true) = positional, Some(false) = sequential

    while let Some(ch) = chars.next() {
        if ch == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                out.push('{');
                continue;
            }
            let mut inner = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '}' {
                    closed = true;
                    break;
                }
                inner.push(c);
            }
            if !closed {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    "muton.str:format: unmatched '{' in template",
                ));
            }
            let (idx_part, spec_part) = match inner.split_once(':') {
                Some((a, b)) => (a.trim(), b.trim()),
                None => (inner.trim(), ""),
            };
            let idx = if idx_part.is_empty() {
                if mode == Some(true) {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        "muton.str:format: cannot mix sequential '{}' and positional '{0}' placeholders",
                    ));
                }
                mode = Some(false);
                let cur = auto_idx;
                auto_idx += 1;
                cur
            } else {
                if mode == Some(false) {
                    return Err(RuntimeError::with_code(
                        "type.mismatch",
                        "muton.str:format: cannot mix sequential '{}' and positional '{0}' placeholders",
                    ));
                }
                mode = Some(true);
                idx_part.parse::<usize>().map_err(|_| {
                    RuntimeError::with_code(
                        "type.mismatch",
                        format!("muton.str:format: invalid placeholder index '{idx_part}'"),
                    )
                })?
            };
            let val = items.get(idx).ok_or_else(|| {
                RuntimeError::with_code(
                    "type.mismatch",
                    format!(
                        "muton.str:format: placeholder index {idx} out of range for array of length {}",
                        items.len()
                    ),
                )
            })?;
            out.push_str(&format_value_with_spec(val, spec_part)?);
        } else if ch == '}' {
            if chars.peek() == Some(&'}') {
                chars.next();
                out.push('}');
            } else {
                return Err(RuntimeError::with_code(
                    "type.mismatch",
                    "muton.str:format: unmatched '}' in template",
                ));
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

// ----------------------------------------------------------------------------
// Built-in `muton.math` high-performance native library (backed by `muton-math`)
// ----------------------------------------------------------------------------

fn expect_num_arg(fn_name: &str, args: &[Value], idx: usize) -> Result<f64, RuntimeError> {
    match args.get(idx) {
        Some(Value::Float(f)) => Ok(*f),
        Some(Value::Int(n)) => Ok(*n as f64),
        Some(other) => Err(RuntimeError::with_code(
            "type.mismatch",
            format!(
                "{fn_name}: argument {} must be numeric, got {other:?}",
                idx + 1
            ),
        )),
        None => Err(RuntimeError::with_code(
            "call.arity_mismatch",
            format!("{fn_name}: missing argument {}", idx + 1),
        )),
    }
}

pub(crate) fn expect_int_arg(fn_name: &str, args: &[Value], idx: usize) -> Result<i64, RuntimeError> {
    match args.get(idx) {
        Some(Value::Int(n)) => Ok(*n),
        Some(other) => Err(RuntimeError::with_code(
            "type.mismatch",
            format!(
                "{fn_name}: argument {} must be integer, got {other:?}",
                idx + 1
            ),
        )),
        None => Err(RuntimeError::with_code(
            "call.arity_mismatch",
            format!("{fn_name}: missing argument {}", idx + 1),
        )),
    }
}

fn expect_num_array_arg(
    fn_name: &str,
    args: &[Value],
    idx: usize,
) -> Result<Vec<f64>, RuntimeError> {
    match args.get(idx) {
        Some(v @ (Value::Array(_) | Value::Bytes(_))) => {
            let elems = v.elements().unwrap_or_default();
            let mut out = Vec::with_capacity(elems.len());
            for (i, e) in elems.iter().enumerate() {
                match e {
                    Value::Float(f) => out.push(*f),
                    Value::Int(n) => out.push(*n as f64),
                    Value::Byte(b) => out.push(f64::from(*b)),
                    other => {
                        return Err(RuntimeError::with_code(
                            "type.mismatch",
                            format!(
                                "{fn_name}: array element [{i}] must be numeric, got {other:?}"
                            ),
                        ))
                    }
                }
            }
            Ok(out)
        }
        Some(other) => Err(RuntimeError::with_code(
            "type.mismatch",
            format!(
                "{fn_name}: argument {} must be numeric array, got {other:?}",
                idx + 1
            ),
        )),
        None => Err(RuntimeError::with_code(
            "call.arity_mismatch",
            format!("{fn_name}: missing argument {}", idx + 1),
        )),
    }
}

fn register_math_builtins(reg: &mut NativeRegistry) {
    // Constants (UPPER_CASE)
    reg.register("muton.math", "PI", |_| Ok(Value::Float(muton_math::PI)));
    reg.register("muton.math", "E", |_| Ok(Value::Float(muton_math::E)));
    reg.register("muton.math", "TAU", |_| Ok(Value::Float(muton_math::TAU)));

    // Scalar math
    reg.register("muton.math", "abs", |args| match args.first() {
        Some(Value::Int(n)) => Ok(Value::Int(n.abs())),
        _ => Ok(Value::Float(muton_math::abs(expect_num_arg(
            "muton.math:abs",
            args,
            0,
        )?))),
    });
    reg.register("muton.math", "floor", |args| {
        Ok(Value::Float(muton_math::floor(expect_num_arg(
            "muton.math:floor",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "ceil", |args| {
        Ok(Value::Float(muton_math::ceil(expect_num_arg(
            "muton.math:ceil",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "round", |args| {
        Ok(Value::Float(muton_math::round(expect_num_arg(
            "muton.math:round",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "trunc", |args| {
        Ok(Value::Float(muton_math::trunc(expect_num_arg(
            "muton.math:trunc",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "sign", |args| {
        Ok(Value::Float(muton_math::sign(expect_num_arg(
            "muton.math:sign",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "sqrt", |args| {
        muton_math::sqrt(expect_num_arg("muton.math:sqrt", args, 0)?)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "cbrt", |args| {
        Ok(Value::Float(muton_math::cbrt(expect_num_arg(
            "muton.math:cbrt",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "exp", |args| {
        Ok(Value::Float(muton_math::exp(expect_num_arg(
            "muton.math:exp",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "ln", |args| {
        muton_math::ln(expect_num_arg("muton.math:ln", args, 0)?)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "log10", |args| {
        muton_math::log10(expect_num_arg("muton.math:log10", args, 0)?)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "log2", |args| {
        muton_math::log2(expect_num_arg("muton.math:log2", args, 0)?)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "sin", |args| {
        Ok(Value::Float(muton_math::sin(expect_num_arg(
            "muton.math:sin",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "cos", |args| {
        Ok(Value::Float(muton_math::cos(expect_num_arg(
            "muton.math:cos",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "tan", |args| {
        Ok(Value::Float(muton_math::tan(expect_num_arg(
            "muton.math:tan",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "asin", |args| {
        muton_math::asin(expect_num_arg("muton.math:asin", args, 0)?)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "acos", |args| {
        muton_math::acos(expect_num_arg("muton.math:acos", args, 0)?)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "atan", |args| {
        Ok(Value::Float(muton_math::atan(expect_num_arg(
            "muton.math:atan",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "atan2", |args| {
        let y = expect_num_arg("muton.math:atan2", args, 0)?;
        let x = expect_num_arg("muton.math:atan2", args, 1)?;
        Ok(Value::Float(muton_math::atan2(y, x)))
    });
    reg.register("muton.math", "sinh", |args| {
        Ok(Value::Float(muton_math::sinh(expect_num_arg(
            "muton.math:sinh",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "cosh", |args| {
        Ok(Value::Float(muton_math::cosh(expect_num_arg(
            "muton.math:cosh",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "tanh", |args| {
        Ok(Value::Float(muton_math::tanh(expect_num_arg(
            "muton.math:tanh",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "deg", |args| {
        Ok(Value::Float(muton_math::deg(expect_num_arg(
            "muton.math:deg",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "rad", |args| {
        Ok(Value::Float(muton_math::rad(expect_num_arg(
            "muton.math:rad",
            args,
            0,
        )?)))
    });
    reg.register("muton.math", "pow", |args| {
        let b = expect_num_arg("muton.math:pow", args, 0)?;
        let e = expect_num_arg("muton.math:pow", args, 1)?;
        Ok(Value::Float(muton_math::pow(b, e)))
    });
    reg.register("muton.math", "min", |args| {
        let a = expect_num_arg("muton.math:min", args, 0)?;
        let b = expect_num_arg("muton.math:min", args, 1)?;
        Ok(Value::Float(muton_math::min(a, b)))
    });
    reg.register("muton.math", "max", |args| {
        let a = expect_num_arg("muton.math:max", args, 0)?;
        let b = expect_num_arg("muton.math:max", args, 1)?;
        Ok(Value::Float(muton_math::max(a, b)))
    });
    reg.register("muton.math", "clamp", |args| {
        let x = expect_num_arg("muton.math:clamp", args, 0)?;
        let lo = expect_num_arg("muton.math:clamp", args, 1)?;
        let hi = expect_num_arg("muton.math:clamp", args, 2)?;
        muton_math::clamp(x, lo, hi)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });

    // Integer math
    reg.register("muton.math", "gcd", |args| {
        let a = expect_int_arg("muton.math:gcd", args, 0)?;
        let b = expect_int_arg("muton.math:gcd", args, 1)?;
        Ok(Value::Int(muton_math::gcd(a, b)))
    });
    reg.register("muton.math", "lcm", |args| {
        let a = expect_int_arg("muton.math:lcm", args, 0)?;
        let b = expect_int_arg("muton.math:lcm", args, 1)?;
        Ok(Value::Int(muton_math::lcm(a, b)))
    });
    reg.register("muton.math", "factorial", |args| {
        let n = expect_int_arg("muton.math:factorial", args, 0)?;
        muton_math::factorial(n)
            .map(Value::Int)
            .map_err(RuntimeError::new)
    });
    // Bitwise logic operations (ADR-007 / ADR-013: replaces core `~`, `&`, `|`, `^`)
    reg.register("muton.math", "bit_not", |args| {
        if args.len() != 1 {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!("muton.math:bit_not expects 1 integer argument, got {}", args.len()),
            ));
        }
        let a = expect_int_arg("muton.math:bit_not", args, 0)?;
        Ok(Value::Int(!a))
    });
    reg.register("muton.math", "bit_and", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!("muton.math:bit_and expects 2 integer arguments, got {}", args.len()),
            ));
        }
        let a = expect_int_arg("muton.math:bit_and", args, 0)?;
        let b = expect_int_arg("muton.math:bit_and", args, 1)?;
        Ok(Value::Int(a & b))
    });
    reg.register("muton.math", "bit_or", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!("muton.math:bit_or expects 2 integer arguments, got {}", args.len()),
            ));
        }
        let a = expect_int_arg("muton.math:bit_or", args, 0)?;
        let b = expect_int_arg("muton.math:bit_or", args, 1)?;
        Ok(Value::Int(a | b))
    });
    reg.register("muton.math", "bit_xor", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!("muton.math:bit_xor expects 2 integer arguments, got {}", args.len()),
            ));
        }
        let a = expect_int_arg("muton.math:bit_xor", args, 0)?;
        let b = expect_int_arg("muton.math:bit_xor", args, 1)?;
        Ok(Value::Int(a ^ b))
    });

    // Vector & statistical operations (pipeline-friendly: `arr >> muton.math:mean`)
    reg.register("muton.math", "sum", |args| {
        let xs = expect_num_array_arg("muton.math:sum", args, 0)?;
        Ok(Value::Float(muton_math::sum(&xs)))
    });
    reg.register("muton.math", "mean", |args| {
        let xs = expect_num_array_arg("muton.math:mean", args, 0)?;
        muton_math::mean(&xs)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "median", |args| {
        let xs = expect_num_array_arg("muton.math:median", args, 0)?;
        muton_math::median(&xs)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "variance", |args| {
        let xs = expect_num_array_arg("muton.math:variance", args, 0)?;
        muton_math::variance(&xs)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "stddev", |args| {
        let xs = expect_num_array_arg("muton.math:stddev", args, 0)?;
        muton_math::stddev(&xs)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "min_all", |args| {
        let xs = expect_num_array_arg("muton.math:min_all", args, 0)?;
        muton_math::min_all(&xs)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "max_all", |args| {
        let xs = expect_num_array_arg("muton.math:max_all", args, 0)?;
        muton_math::max_all(&xs)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.math", "dot", |args| {
        let a = expect_num_array_arg("muton.math:dot", args, 0)?;
        let b = expect_num_array_arg("muton.math:dot", args, 1)?;
        muton_math::dot(&a, &b)
            .map(Value::Float)
            .map_err(RuntimeError::new)
    });
}

// ----------------------------------------------------------------------------
// Built-in `muton.time` calendar & timestamp library (UTC, Howard Hinnant civil)
// ----------------------------------------------------------------------------

fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unix_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Convert Unix timestamp (seconds, UTC) into `(year, month 1..=12, day 1..=31, hour, min, sec, weekday 0=Sun..=6=Sat)`.
fn civil_from_unix(ts: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let days = ts.div_euclid(86_400);
    let secs_of_day = ts.rem_euclid(86_400) as u32;
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;
    // 1970-01-01 was Thursday (4)
    let weekday = (days + 4).rem_euclid(7) as u32;

    // Howard Hinnant's civil_from_days algorithm (exact for all proleptic Gregorian dates)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32; // [1, 12]
    if m <= 2 {
        y += 1;
    }
    (y, m, d, hour, min, sec, weekday)
}

/// Convert UTC calendar components into Unix timestamp (seconds).
fn unix_from_civil(year: i64, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Result<i64, String> {
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || min >= 60
        || sec >= 60
    {
        return Err(format!(
            "invalid calendar date/time: {year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z"
        ));
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    Ok(days * 86_400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64)
}

fn parse_iso_utc(s: &str) -> Result<i64, String> {
    let trimmed = s.trim().trim_end_matches('Z');
    let (date_part, time_part) = match trimmed.split_once('T').or_else(|| trimmed.split_once(' ')) {
        Some((d, t)) => (d, Some(t)),
        None => (trimmed, None),
    };
    let d_parts: Vec<&str> = date_part.split('-').collect();
    if d_parts.len() != 3 {
        return Err(format!("invalid ISO date '{s}' (expected YYYY-MM-DD[THH:MM:SSZ])"));
    }
    let year: i64 = d_parts[0]
        .parse()
        .map_err(|_| format!("invalid year in '{s}'"))?;
    let month: u32 = d_parts[1]
        .parse()
        .map_err(|_| format!("invalid month in '{s}'"))?;
    let day: u32 = d_parts[2]
        .parse()
        .map_err(|_| format!("invalid day in '{s}'"))?;
    let (hour, min, sec) = if let Some(tp) = time_part {
        let t_parts: Vec<&str> = tp.split(':').collect();
        if t_parts.len() != 3 {
            return Err(format!("invalid ISO time '{s}' (expected HH:MM:SS)"));
        }
        let h: u32 = t_parts[0]
            .parse()
            .map_err(|_| format!("invalid hour in '{s}'"))?;
        let m: u32 = t_parts[1]
            .parse()
            .map_err(|_| format!("invalid minute in '{s}'"))?;
        let sec_str = t_parts[2].split('.').next().unwrap_or(t_parts[2]);
        let sc: u32 = sec_str
            .parse()
            .map_err(|_| format!("invalid second in '{s}'"))?;
        (h, m, sc)
    } else {
        (0, 0, 0)
    };
    unix_from_civil(year, month, day, hour, min, sec)
}

fn require_ts_arg(fn_name: &str, args: &[Value]) -> Result<i64, RuntimeError> {
    if args.len() != 1 {
        return Err(RuntimeError::with_code(
            "type.mismatch",
            format!(
                "{fn_name} expects exactly 1 integer timestamp argument, got {} (ADR-012: use `muton.time:now >> {fn_name}` for current time)",
                args.len()
            ),
        ));
    }
    expect_int_arg(fn_name, args, 0)
}

/// Headers as an array of `[name, value]` pairs.
fn expect_header_arg(
    fn_name: &str,
    args: &[Value],
    idx: usize,
) -> Result<Vec<(String, String)>, RuntimeError> {
    let mismatch = || {
        RuntimeError::with_code(
            "type.mismatch",
            format!(
                "{fn_name}: argument {} must be an array of [name, value] string pairs, such as [[\"Authorization\", \"Bearer ...\"]]",
                idx + 1
            ),
        )
    };
    let Some(Value::Array(items)) = args.get(idx) else {
        return Err(mismatch());
    };
    items
        .iter()
        .map(|item| match item {
            Value::Array(pair) => match pair.as_slice() {
                [Value::String(n), Value::String(v)] => {
                    Ok((visible_text(n).to_string(), visible_text(v).to_string()))
                }
                _ => Err(mismatch()),
            },
            _ => Err(mismatch()),
        })
        .collect()
}

fn register_http_builtins(reg: &mut NativeRegistry) {
    reg.register("muton.http", "get", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!("muton.http:get expects 2 arguments (url, timeout_ms), got {}", args.len()),
            ));
        }
        let url = expect_str_arg("muton.http:get", args, 0)?;
        let timeout_ms = expect_int_arg("muton.http:get", args, 1)?;
        let resp = crate::http_client::send_request("GET", url, "", timeout_ms, None)?;
        crate::http_client::ensure_success_body(resp, url).map(Value::str)
    });
    reg.register("muton.http", "post", |args| {
        if args.len() != 3 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "muton.http:post expects 3 arguments (url, body, timeout_ms), got {}",
                    args.len()
                ),
            ));
        }
        let url = expect_str_arg("muton.http:post", args, 0)?;
        let body = expect_str_arg("muton.http:post", args, 1)?;
        let timeout_ms = expect_int_arg("muton.http:post", args, 2)?;
        let resp = crate::http_client::send_request("POST", url, body, timeout_ms, None)?;
        crate::http_client::ensure_success_body(resp, url).map(Value::str)
    });
    reg.register("muton.http", "status", |args| {
        if args.len() != 2 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "muton.http:status expects 2 arguments (url, timeout_ms), got {}",
                    args.len()
                ),
            ));
        }
        let url = expect_str_arg("muton.http:status", args, 0)?;
        let timeout_ms = expect_int_arg("muton.http:status", args, 1)?;
        let resp = crate::http_client::send_request("GET", url, "", timeout_ms, None)?;
        Ok(Value::Int(resp.status as i64))
    });
    reg.register("muton.http", "request", |args| {
        if args.len() != 4 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "muton.http:request expects 4 arguments (method, url, body, timeout_ms), got {}",
                    args.len()
                ),
            ));
        }
        let method = expect_str_arg("muton.http:request", args, 0)?;
        let url = expect_str_arg("muton.http:request", args, 1)?;
        let body = expect_str_arg("muton.http:request", args, 2)?;
        let timeout_ms = expect_int_arg("muton.http:request", args, 3)?;
        let resp = crate::http_client::send_request(method, url, body, timeout_ms, None)?;
        crate::http_client::ensure_success_body(resp, url).map(Value::str)
    });
    // muton.http:request_with_headers(method, url, headers, body, timeout_ms) -> string
    reg.register("muton.http", "request_with_headers", |args| {
        const NAME: &str = "muton.http:request_with_headers";
        check_arity(NAME, args, 5)?;
        let method = expect_str_arg(NAME, args, 0)?;
        let url = expect_str_arg(NAME, args, 1)?;
        let headers = expect_header_arg(NAME, args, 2)?;
        let body = expect_str_arg(NAME, args, 3)?;
        let timeout_ms = expect_int_arg(NAME, args, 4)?;
        let resp = crate::http_client::send_request_with_headers(
            method, url, &headers, body, timeout_ms, None,
        )?;
        crate::http_client::ensure_success_body(resp, url).map(Value::str)
    });
    reg.register("muton.http", "is_unknown_outcome", |args| {
        if args.len() != 1 {
            return Err(RuntimeError::with_code(
                "call.arity_mismatch",
                format!(
                    "muton.http:is_unknown_outcome expects 1 argument (err_code), got {}",
                    args.len()
                ),
            ));
        }
        let code = expect_str_arg("muton.http:is_unknown_outcome", args, 0)?;
        Ok(Value::Bool(crate::http_client::is_unknown_outcome_code(code)))
    });
}

/// `muton.process:exit(code)` ends the running script with that exit code (ADR-029).
fn register_process_builtins(reg: &mut NativeRegistry) {
    reg.register("muton.process", "exit", |args| {
        check_arity("muton.process:exit", args, 1)?;
        let code = expect_int_arg("muton.process:exit", args, 0)?;
        if !(0..=255).contains(&code) {
            return Err(RuntimeError::with_code(
                "value.out_of_range",
                format!("muton.process:exit: code must be 0 to 255, got {code}"),
            ));
        }
        Err(RuntimeError::exit(code))
    });
}

/// Random bytes from the operating system. There is no weaker fallback.
fn random_bytes<const N: usize>() -> Result<[u8; N], RuntimeError> {
    let mut buf = [0u8; N];
    if crate::auth::fill_os_random(&mut buf) {
        Ok(buf)
    } else {
        Err(RuntimeError::with_code(
            "io.error",
            "muton.random: the operating system's random source is not available",
        ))
    }
}

fn random_u64() -> Result<u64, RuntimeError> {
    random_bytes::<8>().map(u64::from_le_bytes)
}

fn register_random_builtins(reg: &mut NativeRegistry) {
    // muton.random:uuid -> string (version 4, RFC 9562)
    reg.register("muton.random", "uuid", |args| {
        check_arity("muton.random:uuid", args, 0)?;
        let mut b = random_bytes::<16>()?;
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        let mut out = String::with_capacity(36);
        for (i, byte) in b.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                out.push('-');
            }
            out.push_str(&format!("{byte:02x}"));
        }
        Ok(Value::str(out))
    });
    // muton.random:integer(min, max) -> integer, both ends included
    reg.register("muton.random", "integer", |args| {
        check_arity("muton.random:integer", args, 2)?;
        let min = expect_int_arg("muton.random:integer", args, 0)?;
        let max = expect_int_arg("muton.random:integer", args, 1)?;
        if min > max {
            return Err(RuntimeError::with_code(
                "value.out_of_range",
                format!("muton.random:integer: min ({min}) is greater than max ({max})"),
            ));
        }
        let span = max.wrapping_sub(min) as u64;
        let offset = if span == u64::MAX {
            random_u64()?
        } else {
            // Draw again above the largest multiple, so that every value is equally likely.
            let count = span + 1;
            let limit = u64::MAX - (u64::MAX % count + 1) % count;
            loop {
                let r = random_u64()?;
                if r <= limit {
                    break r % count;
                }
            }
        };
        Ok(Value::Int(min.wrapping_add(offset as i64)))
    });
    // muton.random:float -> float in [0, 1)
    reg.register("muton.random", "float", |args| {
        check_arity("muton.random:float", args, 0)?;
        Ok(Value::Float((random_u64()? >> 11) as f64 / (1u64 << 53) as f64))
    });
}

fn register_time_builtins(reg: &mut NativeRegistry) {
    reg.register("muton.time", "now", |_| Ok(Value::Int(unix_now_secs())));
    reg.register("muton.time", "now_ms", |_| Ok(Value::Int(unix_now_ms())));
    reg.register("muton.time", "iso", |args| {
        let ts = require_ts_arg("muton.time:iso", args)?;
        let (y, m, d, h, mi, s, _) = civil_from_unix(ts);
        Ok(Value::str(format!(
            "{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z"
        )))
    });
    reg.register("muton.time", "date", |args| {
        let ts = require_ts_arg("muton.time:date", args)?;
        let (y, m, d, _, _, _, _) = civil_from_unix(ts);
        Ok(Value::str(format!("{y:04}-{m:02}-{d:02}")))
    });
    reg.register("muton.time", "year", |args| {
        let ts = require_ts_arg("muton.time:year", args)?;
        Ok(Value::Int(civil_from_unix(ts).0))
    });
    reg.register("muton.time", "month", |args| {
        let ts = require_ts_arg("muton.time:month", args)?;
        Ok(Value::Int(civil_from_unix(ts).1 as i64))
    });
    reg.register("muton.time", "day", |args| {
        let ts = require_ts_arg("muton.time:day", args)?;
        Ok(Value::Int(civil_from_unix(ts).2 as i64))
    });
    reg.register("muton.time", "hour", |args| {
        let ts = require_ts_arg("muton.time:hour", args)?;
        Ok(Value::Int(civil_from_unix(ts).3 as i64))
    });
    reg.register("muton.time", "minute", |args| {
        let ts = require_ts_arg("muton.time:minute", args)?;
        Ok(Value::Int(civil_from_unix(ts).4 as i64))
    });
    reg.register("muton.time", "second", |args| {
        let ts = require_ts_arg("muton.time:second", args)?;
        Ok(Value::Int(civil_from_unix(ts).5 as i64))
    });
    reg.register("muton.time", "weekday", |args| {
        let ts = require_ts_arg("muton.time:weekday", args)?;
        Ok(Value::Int(civil_from_unix(ts).6 as i64))
    });
    reg.register("muton.time", "weekday_name", |args| {
        const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let ts = require_ts_arg("muton.time:weekday_name", args)?;
        let idx = civil_from_unix(ts).6 as usize;
        Ok(Value::str(NAMES[idx].to_string()))
    });
    reg.register("muton.time", "make_date", |args| {
        if args.len() != 3 {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!(
                    "muton.time:make_date expects exactly 3 integer arguments (y, m, d), got {}",
                    args.len()
                ),
            ));
        }
        let y = expect_int_arg("muton.time:make_date", args, 0)?;
        let m = expect_int_arg("muton.time:make_date", args, 1)? as u32;
        let d = expect_int_arg("muton.time:make_date", args, 2)? as u32;
        unix_from_civil(y, m, d, 0, 0, 0)
            .map(Value::Int)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.time", "make", |args| {
        if args.len() != 6 {
            return Err(RuntimeError::with_code(
                "type.mismatch",
                format!(
                    "muton.time:make expects exactly 6 integer arguments (y, m, d, h, mi, s), got {} (use muton.time:make_date for date-only)",
                    args.len()
                ),
            ));
        }
        let y = expect_int_arg("muton.time:make", args, 0)?;
        let m = expect_int_arg("muton.time:make", args, 1)? as u32;
        let d = expect_int_arg("muton.time:make", args, 2)? as u32;
        let h = expect_int_arg("muton.time:make", args, 3)? as u32;
        let mi = expect_int_arg("muton.time:make", args, 4)? as u32;
        let s = expect_int_arg("muton.time:make", args, 5)? as u32;
        unix_from_civil(y, m, d, h, mi, s)
            .map(Value::Int)
            .map_err(RuntimeError::new)
    });
    reg.register("muton.time", "parse_iso", |args| {
        let s = expect_str_arg("muton.time:parse_iso", args, 0)?;
        parse_iso_utc(s)
            .map(Value::Int)
            .map_err(RuntimeError::new)
    });
    // Thread-first pipeline-friendly arithmetic: `ts >> muton.time:add_days(7)`
    reg.register("muton.time", "add_days", |args| {
        let ts = expect_int_arg("muton.time:add_days", args, 0)?;
        let days = expect_int_arg("muton.time:add_days", args, 1)?;
        Ok(Value::Int(ts + days * 86_400))
    });
    reg.register("muton.time", "add_hours", |args| {
        let ts = expect_int_arg("muton.time:add_hours", args, 0)?;
        let hours = expect_int_arg("muton.time:add_hours", args, 1)?;
        Ok(Value::Int(ts + hours * 3600))
    });
    reg.register("muton.time", "add_secs", |args| {
        let ts = expect_int_arg("muton.time:add_secs", args, 0)?;
        let secs = expect_int_arg("muton.time:add_secs", args, 1)?;
        Ok(Value::Int(ts + secs))
    });
    reg.register("muton.time", "diff_secs", |args| {
        let a = expect_int_arg("muton.time:diff_secs", args, 0)?;
        let b = expect_int_arg("muton.time:diff_secs", args, 1)?;
        Ok(Value::Int(a - b))
    });
    reg.register("muton.time", "sleep_ms", |args| {
        let ms = expect_int_arg("muton.time:sleep_ms", args, 0)?;
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms as u64));
        }
        Ok(Value::Bool(true))
    });
}

// ----------------------------------------------------------------------------
// Built-in `muton.env` environment & OS info library
// ----------------------------------------------------------------------------

fn register_env_builtins(reg: &mut NativeRegistry) {
    reg.register("muton.env", "get", |args| {
        let key = expect_str_arg("muton.env:get", args, 0)?;
        std::env::var(key).map(Value::str).map_err(|_| {
            RuntimeError::with_code(
                "env.not_found",
                format!("environment variable '{key}' is not set"),
            )
        })
    });
    reg.register("muton.env", "get_or", |args| {
        let key = expect_str_arg("muton.env:get_or", args, 0)?;
        let fallback = expect_str_arg("muton.env:get_or", args, 1)?;
        Ok(Value::str(
            std::env::var(key).unwrap_or_else(|_| fallback.to_string()),
        ))
    });
    reg.register("muton.env", "has", |args| {
        let key = expect_str_arg("muton.env:has", args, 0)?;
        Ok(Value::Bool(std::env::var_os(key).is_some()))
    });
    reg.register("muton.env", "keys", |_| {
        let mut keys: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
        keys.sort();
        Ok(Value::array(keys.into_iter().map(Value::str).collect()))
    });
    reg.register("muton.env", "cwd", |_| {
        std::env::current_dir()
            .map(|p| Value::str(p.to_string_lossy().into_owned()))
            .map_err(|e| {
                RuntimeError::with_code("io.error", format!("muton.env:cwd failed: {e}"))
            })
    });
    reg.register("muton.env", "os", |_| {
        Ok(Value::str(std::env::consts::OS.to_string()))
    });
    reg.register("muton.env", "arch", |_| {
        Ok(Value::str(std::env::consts::ARCH.to_string()))
    });
    reg.register("muton.env", "args", |_| {
        Ok(Value::array(
            std::env::args().map(Value::str).collect(),
        ))
    });
    reg.register("muton.env", "pid", |_| {
        Ok(Value::Int(std::process::id() as i64))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn write_atomic_keeps_permissions_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("muton_write_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;

        for m in [0o600, 0o640, 0o755] {
            let f = dir.join("f.txt");
            fs::write(&f, "old").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(m)).unwrap();
            write_atomic(&f, b"new").unwrap();
            assert_eq!(fs::read_to_string(&f).unwrap(), "new");
            assert_eq!(mode(&f), m);
        }

        // A new file gets the same permissions as a plain write.
        fs::write(dir.join("plain"), "x").unwrap();
        write_atomic(&dir.join("fresh"), b"x").unwrap();
        assert_eq!(mode(&dir.join("fresh")), mode(&dir.join("plain")));

        // Relative link through another link, and a link whose target does not exist yet.
        fs::write(dir.join("sub/real.txt"), "old").unwrap();
        symlink("sub/real.txt", dir.join("l1")).unwrap();
        symlink("l1", dir.join("l2")).unwrap();
        write_atomic(&dir.join("l2"), b"via link").unwrap();
        assert_eq!(fs::read_to_string(dir.join("sub/real.txt")).unwrap(), "via link");
        symlink("sub/later.txt", dir.join("dangling")).unwrap();
        write_atomic(&dir.join("dangling"), b"later").unwrap();
        assert_eq!(fs::read_to_string(dir.join("sub/later.txt")).unwrap(), "later");
        for l in ["l1", "l2", "dangling"] {
            assert!(fs::symlink_metadata(dir.join(l)).unwrap().file_type().is_symlink());
        }

        // Link loops and directories fail without changing anything or leaving temporary files.
        symlink("loop", dir.join("loop")).unwrap();
        assert!(write_atomic(&dir.join("loop"), b"x").is_err());
        assert!(write_atomic(&dir.join("sub"), b"x").is_err());
        for d in [dir.clone(), dir.join("sub")] {
            for e in fs::read_dir(d).unwrap() {
                let name = e.unwrap().file_name().into_string().unwrap();
                assert!(!name.contains("muton-tmp"), "left {name}");
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}

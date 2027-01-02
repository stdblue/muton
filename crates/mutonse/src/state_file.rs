//! State file (`RootStateSnapshot`): values, the attributes that protect them, and the
//! definitions (`func` / `contract`) that work on them (ADR-026).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use muton_lang::ast::{ContractDecl, DefSource, FuncDecl, Item, Stmt, Visibility};
use prost::Message;

use crate::executor::{FuncRegistry, value_matches_type};
use crate::mesh::{proto_to_value, value_to_proto};
use crate::pb;
use crate::value::{Value, array_nesting};
use crate::{Engine, ImportOrigin, auth, event_log, serializer};

/// Format 1 held values, visibility and public namespaces only. It can still be read.
///
/// Format 3 has the same fields as 2 and is written only if a `byte` or `byte[]` is inside.
/// Versions before 0.4.1 would read those as nothing; they reject format 3 instead (ADR-028).
const STATE_FORMAT_VERSION: u32 = 3;
const STATE_FORMAT_WITHOUT_BYTES: u32 = 2;

/// Envelope wrapping newly written state files so truncation, trailing garbage,
/// and bit flips are detected before decoding:
///   magic   (5 bytes): `MTNS\x01`
///   length  (8 bytes): payload byte length, little-endian `u64`
///   crc32   (4 bytes): IEEE CRC-32 of payload, little-endian `u32`
///   payload (N bytes): encoded `pb::RootStateSnapshot`
/// Legacy raw Protobuf v1/v2 files without the magic prefix remain readable.
const STATE_ENVELOPE_MAGIC: &[u8; 5] = b"MTNS\x01";
const STATE_ENVELOPE_HEADER_LEN: usize = 5 + 8 + 4;

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn encode_state_envelope(payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u64;
    let crc = crc32_ieee(payload);
    let mut out = Vec::with_capacity(STATE_ENVELOPE_HEADER_LEN + payload.len());
    out.extend_from_slice(STATE_ENVELOPE_MAGIC);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn decode_state_payload(bytes: &[u8]) -> Result<pb::RootStateSnapshot, String> {
    let payload = if bytes.starts_with(STATE_ENVELOPE_MAGIC) {
        if bytes.len() < STATE_ENVELOPE_HEADER_LEN {
            return Err("state file envelope is truncated".to_string());
        }
        let expected_len =
            u64::from_le_bytes(bytes[5..13].try_into().expect("slice length is 8"));
        let expected_crc =
            u32::from_le_bytes(bytes[13..17].try_into().expect("slice length is 4"));
        let body = &bytes[STATE_ENVELOPE_HEADER_LEN..];
        if (body.len() as u64) != expected_len {
            return Err(format!(
                "state file length mismatch (expected {expected_len} byte(s), got {})",
                body.len()
            ));
        }
        let actual_crc = crc32_ieee(body);
        if actual_crc != expected_crc {
            return Err(format!(
                "state file checksum mismatch (expected {expected_crc:#010x}, got {actual_crc:#010x})"
            ));
        }
        body
    } else {
        bytes
    };
    pb::RootStateSnapshot::decode(payload).map_err(|e| format!("failed to decode: {e}"))
}

/// Writing a temporary file takes seconds at most. An older one was left by a killed process.
const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn temp_file_prefix(file_name: &str) -> String {
    format!(".{file_name}.muton-tmp-")
}

/// Remove temporary files that a killed process left next to the state file `path`. The age limit
/// keeps files that another engine is writing right now. Failures are harmless and ignored.
pub(crate) fn remove_stale_temp_files(path: &Path) {
    let Some(name) = path.file_name() else {
        return;
    };
    let prefix = temp_file_prefix(&name.to_string_lossy());
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
        let stale = entry.file_name().to_string_lossy().starts_with(&prefix)
            && entry.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > STALE_TEMP_AGE)
            });
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Persist `bytes` to `path` via a unique sibling temp file, `sync_all`,
/// atomic rename (without ever deleting `path` first), and parent directory sync.
fn write_state_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => {
            auth::ensure_private_dir(p)?;
            p
        }
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("state file path '{}' has no valid file name", path.display()))?
        .to_string_lossy();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        "{}{}-{seq}",
        temp_file_prefix(&file_name),
        std::process::id()
    ));

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to atomically save state file '{}': {err}",
            path.display()
        ));
    }

    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        use std::io::ErrorKind;
        match dir.sync_all() {
            Err(e) if !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => {
                return Err(format!(
                    "failed to sync state directory '{}': {e}",
                    parent.display()
                ));
            }
            _ => {}
        }
    }
    auth::restrict_file_permissions(path);
    Ok(())
}

/// Deepest array stored as nested Protobuf messages. Protobuf decoders stop at 100 nested
/// messages (two per array level), so deeper values are stored as text.
const MAX_PROTO_NESTING: usize = 32;

/// Line numbers are restored by padding; larger ones are not worth the memory.
const MAX_PADDED_LINE: u32 = 1_000_000;

pub(crate) fn object_entry(path: String, val: &Value, visibility: u32) -> pb::PersistedObjectEntry {
    let deep = matches!(val, Value::Array(items)
        if array_nesting(items).is_none_or(|d| d > MAX_PROTO_NESTING));
    let (value, value_text) = if deep {
        (None, serializer::encode_value(val))
    } else {
        (Some(value_to_proto(val)), String::new())
    };
    pb::PersistedObjectEntry {
        path,
        value,
        visibility,
        value_text,
    }
}

pub(crate) fn entry_value(entry: &pb::PersistedObjectEntry) -> Result<Value, String> {
    if entry.value_text.is_empty() {
        Ok(entry.value.as_ref().map_or(Ok(Value::Void), proto_to_value)?)
    } else {
        serializer::decode_value(&entry.value_text)
    }
}

fn visibility_code(vis: Visibility) -> u32 {
    match vis {
        Visibility::Private => 0,
        Visibility::Protected => 1,
        Visibility::Public => 2,
    }
}

fn visibility_from(code: u32) -> Visibility {
    match code {
        1 => Visibility::Protected,
        2 => Visibility::Public,
        _ => Visibility::Private,
    }
}

/// Definitions in the order they must be registered again.
struct Definitions(BTreeMap<DefKey, Vec<pb::SourceItem>>);

/// `current` is false for a standalone func whose name another file took over later; those are
/// registered first, so that free variables keep resolving in the later file.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct DefKey {
    current: bool,
    boundary: String,
    path: String,
    preamble: Vec<String>,
}

impl Definitions {
    fn add(&mut self, current: bool, boundary: &str, owner: &str, name: &str, source: &DefSource) {
        // Libraries and generated functions carry no source: they come back with their `import`
        // or with the next run of the declaration.
        let Some(def) = &source.0 else { return };
        let key = DefKey {
            current,
            boundary: boundary.to_string(),
            path: def.path.clone().unwrap_or_default(),
            preamble: def
                .aliases
                .iter()
                .map(|(alias, path)| format!("use {} as {alias};", path.join(".")))
                .collect(),
        };
        self.0.entry(key).or_default().push(pb::SourceItem {
            owner: owner.to_string(),
            name: name.to_string(),
            source: def.text.clone(),
            line: def.line as u32,
            column: def.column as u32,
        });
    }

    fn collect(reg: &FuncRegistry, engine_id: &str) -> Vec<pb::DefinitionSource> {
        let mut defs = Definitions(BTreeMap::new());
        let ns = |script: &str| format!("mutonse.{engine_id}.{script}");
        for (name, decl) in &reg.contracts {
            defs.add(true, "", "", name, &decl.source);
        }
        for ((owner, name), decl) in &reg.module_funcs {
            if let Some(boundary) = reg.module_func_origins.get(&(owner.clone(), name.clone())) {
                if !owner.starts_with("__arg.") {
                    defs.add(true, boundary, owner, name, &decl.source);
                }
            }
        }
        for (name, decl) in &reg.script_funcs {
            let origin = reg.script_func_origins.get(name);
            let current = origin.is_some_and(|o| {
                o.strip_prefix(&ns("")).is_some_and(FuncRegistry::is_script_scope)
            });
            let boundary = match origin {
                Some(o) if current => o.clone(),
                _ => ns("repl"),
            };
            defs.add(current, &boundary, "", name, &decl.source);
        }
        for (name, origins) in &reg.imported_funcs {
            for (script, decl) in origins {
                let boundary = ns(script);
                let current = reg.script_func_origins.get(name) == Some(&boundary);
                defs.add(current, &boundary, "", name, &decl.source);
            }
        }
        defs.0
            .into_iter()
            .map(|(key, mut items)| {
                items.sort_by(|a, b| (a.line, a.column, &a.name).cmp(&(b.line, b.column, &b.name)));
                pb::DefinitionSource {
                    boundary: key.boundary,
                    source_path: key.path,
                    preamble: key.preamble,
                    items,
                }
            })
            .collect()
    }
}

enum Definition {
    Func(FuncDecl),
    Contract(ContractDecl),
}

/// Parse one saved definition again. Nothing is executed.
fn parse_definition(def: &pb::DefinitionSource, item: &pb::SourceItem) -> Result<Definition, String> {
    let describe = |msg: String| {
        let file = if def.source_path.is_empty() { "<repl>" } else { &def.source_path };
        format!("definition of '{}' ({file}:{}): {msg}", item.name, item.line)
    };
    // Pad so that errors inside the function keep pointing at the original line and column.
    let (line, column) = if item.line <= MAX_PADDED_LINE && item.column <= MAX_PADDED_LINE {
        (item.line.max(1), item.column.max(1))
    } else {
        (1, 1)
    };
    let mut text = "\n".repeat(line as usize - 1);
    text.push_str(&" ".repeat(column as usize - 1));
    text.push_str(&item.source);

    let mut aliases = Vec::new();
    for item in muton_lang::parse(&def.preamble.join("\n")).map_err(|e| describe(e.to_string()))?.items {
        match item {
            Item::Stmt(Stmt::Use { path, alias, .. }) => aliases.push((alias, path)),
            _ => return Err(describe("expected only 'use ... as ...;' before it".to_string())),
        }
    }
    let mut program = muton_lang::parse(&text).map_err(|e| describe(e.to_string()))?;
    if program.items.len() != 1 {
        return Err(describe("expected exactly one definition".to_string()));
    }
    let path = (!def.source_path.is_empty()).then_some(def.source_path.as_str());
    muton_lang::alias::resolve_saved_definition(&mut program, &aliases, &text, path)
        .map_err(|e| describe(e.to_string()))?;
    match program.items.pop() {
        Some(Item::Func(f)) if f.name == item.name => Ok(Definition::Func(f)),
        Some(Item::Contract(c)) if c.name == item.name => Ok(Definition::Contract(c)),
        _ => Err(describe("not a func or contract of this name".to_string())),
    }
}

/// Rewrites paths of the engine that saved the file (`mutonse.<old id>.*`) to this engine.
struct Remap {
    old: String,
    new: String,
}

impl Remap {
    fn path(&self, path: String) -> String {
        match path.strip_prefix(&self.old) {
            Some(rest) if self.old != "mutonse." && (rest.is_empty() || rest.starts_with('.')) => {
                format!("{}{rest}", self.new)
            }
            _ => path,
        }
    }

    fn paths(&self, paths: Vec<String>) -> Vec<String> {
        paths.into_iter().map(|p| self.path(p)).collect()
    }
}

impl Engine {
    /// Durably write the local root state (values, attributes, definitions) to a state file
    /// wrapped in a checksummed envelope via atomic replacement. Returns the number of objects.
    pub fn save_state(&self, path: impl AsRef<Path>) -> Result<usize, String> {
        let path = path.as_ref();
        let payload = self.state_snapshot();
        let count = payload.objects.len();
        let encoded = payload.encode_to_vec();
        let framed = encode_state_envelope(&encoded);
        write_state_atomic(path, &framed)?;
        remove_stale_temp_files(path);
        Ok(count)
    }

    fn state_snapshot(&self) -> pb::RootStateSnapshot {
        let self_prefix = format!("mutonse.{}.", self.id);
        // Objects of connected peers (`mutonse.<other id>.*`) belong to those engines.
        let is_local = |p: &String| !p.starts_with("mutonse.") || p.starts_with(&self_prefix);

        // Lock order: `graph` -> `funcs` -> `loaded_imports` (leaf lock) for a single point-in-time snapshot.
        let g = self.graph.read().expect("object graph poisoned");
        let reg = self.funcs.read().expect("func registry poisoned");
        let imports = self
            .loaded_imports
            .lock()
            .expect("loaded_imports poisoned")
            .iter()
            .map(|(name, origin)| pb::PersistedImport {
                name: name.clone(),
                base_dir: match origin {
                    ImportOrigin::Library(root) => root.to_string_lossy().to_string(),
                    _ => String::new(),
                },
                optional: matches!(origin, ImportOrigin::Plugin),
            })
            .collect();
        let local = |paths: &mut dyn Iterator<Item = &String>| -> Vec<String> {
            paths.filter(|p| is_local(p)).cloned().collect()
        };
        let snapshot = &g.current_node().snapshot;
        let has_bytes = snapshot.iter().any(|(p, v)| is_local(p) && v.has_bytes())
            || reg
                .member_type_constraints
                .iter()
                .any(|(p, t)| is_local(p) && matches!(t.as_str(), "byte" | "byte[]"));
        pb::RootStateSnapshot {
            format_version: if has_bytes { STATE_FORMAT_VERSION } else { STATE_FORMAT_WITHOUT_BYTES },
            engine_id: self.id.clone(),
            objects: snapshot
                .iter()
                .filter(|(p, _)| is_local(p))
                .map(|(p, v)| object_entry(p.clone(), v, visibility_code(g.visibility(p))))
                .collect(),
            public_namespaces: local(&mut g.public_namespaces().iter()),
            const_paths: local(&mut g.const_paths().iter()),
            strict_paths: local(&mut g.strict_paths().iter()),
            frozen_paths: local(&mut g.frozen_paths().iter()),
            member_types: reg
                .member_type_constraints
                .iter()
                .filter(|(p, _)| is_local(p))
                .map(|(p, t)| pb::TypedPath {
                    path: p.clone(),
                    type_name: t.clone(),
                })
                .collect(),
            contract_fields: reg
                .contract_protected_fields
                .iter()
                .filter(|(p, _)| is_local(p))
                .map(|(p, t)| pb::TypedPath {
                    path: p.clone(),
                    type_name: t.clone().unwrap_or_default(),
                })
                .collect(),
            declared_boundaries: local(&mut reg.declared_boundaries.iter()),
            shared_namespaces: local(&mut g.shared_namespaces().iter()),
            definitions: Definitions::collect(&reg, &self.id),
            next_script_id: self.script_counter.load(Ordering::Relaxed) as u64,
            next_anonymous_id: self.anon_counter.load(Ordering::Relaxed) as u64,
            engine_roots: reg.engine_roots.iter().cloned().collect(),
            shared_roots: reg.shared_roots.iter().cloned().collect(),
            imports,
        }
    }

    /// Restore the root state from a state file: all of it, or (on any error) none of it.
    /// Definitions are registered without running anything, except that imported libraries are
    /// loaded again. Returns `Ok(0)` if the file does not yet exist.
    pub fn load_state(&self, path: impl AsRef<Path>) -> Result<usize, String> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(0);
        }
        let bytes = fs::read(path)
            .map_err(|e| format!("failed to read state file '{}': {e}", path.display()))?;
        let snap = decode_state_payload(&bytes)
            .map_err(|e| format!("failed to load state file '{}': {e}", path.display()))?;
        if !(1..=STATE_FORMAT_VERSION).contains(&snap.format_version) {
            return Err(format!(
                "unsupported state file format version {} (expected 1 to {STATE_FORMAT_VERSION})",
                snap.format_version
            ));
        }
        self.restore_snapshot(snap)
    }

    /// Import the saved libraries again. A library imports others by name, so the directories they
    /// were found in are searched (last) while this runs.
    fn load_saved_imports(&self, imports: Vec<pb::PersistedImport>) -> Result<(), String> {
        let configured = self.search_paths.read().expect("search_paths poisoned").clone();
        for import in &imports {
            if Path::new(&import.base_dir).is_absolute() {
                self.add_search_path(&import.base_dir);
            }
        }
        let result = imports.iter().try_for_each(|import| {
            let parts: Vec<String> = import.name.split('.').map(str::to_string).collect();
            let base = (!import.base_dir.is_empty()).then(|| PathBuf::from(&import.base_dir));
            match self.resolve_imports(&[parts], base.as_deref(), &mut Default::default()) {
                Err(e) if import.optional => {
                    self.log_event(
                        event_log::LogLevel::Warn,
                        "state",
                        format!("plugin '{}' is not available after restore: {e}", import.name),
                    );
                    Ok(())
                }
                other => other.map_err(|e| format!("import '{}': {e}", import.name)),
            }
        });
        *self.search_paths.write().expect("search_paths poisoned") = configured;
        result
    }

    fn restore_snapshot(&self, snap: pb::RootStateSnapshot) -> Result<usize, String> {
        let remap = Remap {
            old: format!("mutonse.{}", snap.engine_id),
            new: format!("mutonse.{}", self.id),
        };
        let engine_dot = format!("mutonse.{}.", self.id);

        // 1. Read everything before touching the engine.
        let mut objects = Vec::with_capacity(snap.objects.len());
        let mut engine_roots = snap.engine_roots;
        for entry in snap.objects {
            let val = entry_value(&entry).map_err(|e| format!("value of '{}': {e}", entry.path))?;
            let vis = visibility_from(entry.visibility);
            let path = remap.path(entry.path);
            // Format 1 has no list of engine roots; they follow from what is visible.
            if vis != Visibility::Private {
                if let Some(root) = path.strip_prefix(&engine_dot).and_then(|r| r.split('.').next()) {
                    if !root.is_empty() && root != "repl" {
                        engine_roots.push(root.to_string());
                    }
                }
            }
            objects.push((path, val, vis));
        }
        let mut definitions = Vec::new();
        for def in &snap.definitions {
            for item in &def.items {
                definitions.push((
                    remap.path(def.boundary.clone()),
                    remap.path(item.owner.clone()),
                    parse_definition(def, item)?,
                ));
            }
        }

        // 2. Load the libraries the definitions use. This is the last step that can fail.
        let fresh = self.graph.read().expect("object graph poisoned").is_pristine();
        self.load_saved_imports(snap.imports)?;

        // 3. Put everything in place.
        let mut g = self.graph.write().expect("object graph poisoned");
        let mut reg = self.funcs.write().expect("func registry poisoned");
        for (boundary, owner, def) in definitions {
            match def {
                Definition::Contract(c) => {
                    reg.contracts.insert(c.name.clone(), c);
                }
                Definition::Func(f) if owner.is_empty() => {
                    let script = boundary.strip_prefix(&engine_dot).unwrap_or(&boundary);
                    reg.register_standalone_with_origin(&self.id, script, f);
                }
                Definition::Func(f) => {
                    let key = (owner, f.name.clone());
                    reg.module_func_origins.insert(key.clone(), boundary);
                    reg.module_funcs.insert(key, f);
                }
            }
        }
        for t in snap.member_types {
            reg.member_type_constraints.insert(remap.path(t.path), t.type_name);
        }
        for t in snap.contract_fields {
            let required = (!t.type_name.is_empty()).then_some(t.type_name);
            reg.contract_protected_fields.insert(remap.path(t.path), required);
        }
        reg.declared_boundaries.extend(remap.paths(snap.declared_boundaries));
        reg.engine_roots.extend(engine_roots);
        reg.shared_roots.extend(snap.shared_roots);

        // A peer may have written a value of another type; the state is restored as it was.
        for (path, val, _) in &objects {
            let expected = reg
                .member_type_constraints
                .get(path)
                .or_else(|| reg.contract_protected_fields.get(path).and_then(Option::as_ref));
            if let Some(expected) = expected {
                if !value_matches_type(val, expected) {
                    self.log_event(
                        event_log::LogLevel::Warn,
                        "state",
                        format!("'{path}' is declared as '{expected}' but the restored value has another type"),
                    );
                }
            }
        }
        drop(reg);

        let count = g.restore_state(objects, remap.paths(snap.public_namespaces));
        for ns in remap.paths(snap.shared_namespaces) {
            g.mark_shared_namespace(ns);
        }
        for p in remap.paths(snap.const_paths) {
            g.mark_const(p);
        }
        for p in remap.paths(snap.strict_paths) {
            g.mark_strict(p);
        }
        g.freeze_restored(remap.paths(snap.frozen_paths));
        if fresh {
            // Nothing of this process can be undone yet.
            g.commit();
        }
        self.script_counter
            .fetch_max(snap.next_script_id as usize, Ordering::Relaxed);
        self.anon_counter
            .fetch_max(snap.next_anonymous_id as usize, Ordering::Relaxed);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("muton_state_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn engine(id: &str) -> Engine {
        let e = Engine::new(id);
        e.add_search_path(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std"));
        e
    }

    /// Save `from` and restore it into an engine with another id, like a restart.
    fn restart(from: Engine, dir: &Path, id: &str) -> Engine {
        let file = dir.join("state.bin");
        from.save_state(&file).unwrap();
        drop(from);
        let to = engine(id);
        to.enable_state_file(&file).unwrap();
        to
    }

    fn repl(e: &Engine, src: &str) -> String {
        e.run_interactive(src).unwrap().stdout
    }

    fn code(e: &Engine, src: &str) -> String {
        let out = e.run_interactive(&format!(
            "try {{ {src} stdout << \"ok\"; }} recover (err) {{ stdout << err.code; }}"
        ));
        out.unwrap().stdout
    }

    #[test]
    fn funcs_come_back_without_running_the_script() {
        let dir = temp_dir("funcs");
        let log = dir.join("log.txt").to_string_lossy().replace('\\', "/");
        fs::write(
            dir.join("inc.mtn"),
            "use muton.str as T;\nconst LIM = 5;\nvar n = 0;\nfunc hit() { n = n + 1; return T:trim(\" hit \"); }\n",
        )
        .unwrap();
        fs::write(
            dir.join("main.mtn"),
            format!(
                "import muton.fs;\nimport muton.str as S;\nwarding inc \"inc.mtn\";\n\
                 muton.fs:write(\"{log}\", \"run\");\n\
                 public api {{ var calls = 0; func clean(s) {{ calls = calls + 1; return S:trim(s); }} }}\n\
                 public wrap {{ func go() {{ return inc:hit(); }} }}\n\
                 func twice(x) {{ return x * 2; }}\n"
            ),
        )
        .unwrap();
        let a = engine("st_a");
        a.run_file(dir.join("main.mtn")).unwrap();
        repl(&a, "func old() { return 1; }");
        repl(&a, "func old() { return 2; }");
        fs::remove_file(dir.join("log.txt")).unwrap();
        // The scripts are not read again.
        fs::remove_file(dir.join("main.mtn")).unwrap();
        fs::remove_file(dir.join("inc.mtn")).unwrap();

        let b = restart(a, &dir, "st_b");
        assert_eq!(repl(&b, "stdout << api:clean(\"  x \") << api.calls;"), "x1");
        assert_eq!(repl(&b, "stdout << wrap:go();"), "hit");
        assert_eq!(b.read("mutonse.st_b.main.inc.n"), Some(Value::Int(1)));
        assert_eq!(repl(&b, "stdout << old() << twice(4);"), "28");
        assert!(b.graph.read().unwrap().is_const("mutonse.st_b.main.inc.LIM"));
        assert!(!dir.join("log.txt").exists());

        // A second restart works from the restored definitions.
        let c = restart(b, &dir, "st_c");
        assert_eq!(repl(&c, "stdout << api:clean(\" y \") << api.calls << old();"), "y22");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protection_comes_back() {
        let dir = temp_dir("attrs");
        let a = engine("st_a");
        repl(
            &a,
            "public contract Named { var name:string; }\n\
             const K = 1;\nstrict var s = 1;\n\
             o { const C = 1 + 1; var n:integer = 1; }\n\
             p : Named { var name = \"x\"; }\n\
             fz { var a = 1; }\nempty { }\nfz:freeze;",
        );
        let b = restart(a, &dir, "st_b");
        assert_eq!(code(&b, "K = 2;"), "access.readonly");
        assert_eq!(code(&b, "o.C = 3;"), "access.readonly");
        assert_eq!(code(&b, "o.n = \"a\";"), "type.mismatch");
        assert_eq!(code(&b, "p.name = 1;"), "contract.violation");
        assert_eq!(code(&b, "p:delete(\"name\");"), "contract.violation");
        assert_eq!(code(&b, "fz.a = 2;"), "access.readonly");
        assert_eq!(code(&b, "empty.x = 2;"), "ok");
        assert!(b.graph.read().unwrap().is_strict("mutonse.st_b.repl.s"));
        // The contract itself can be used again.
        assert!(b.run_interactive("q : Named { var other = 1; }").is_err());
        assert_eq!(code(&b, "fz:unfreeze; fz.a = 2;"), "ok");
        assert!(!b.undo() || b.read("mutonse.st_b.repl.K") == Some(Value::Int(1)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn running_the_same_file_again() {
        let dir = temp_dir("rerun");
        let run = |e: &Engine, src: &str| {
            fs::write(dir.join("app.mtn"), src).unwrap();
            e.run_file(dir.join("app.mtn"))
        };
        let src = "const K = 1 + 1;\nconst A = [1, 2];\no { const C = 3; const D = 2 * 2; var n:integer = 0; }\n\
                   const cb { var z = 1; var y = z + 1; }\n\
                   loop { const T = K; break; }\no.n = o.n + 1;\n";
        let a = engine("st_a");
        run(&a, src).unwrap();
        run(&a, src).unwrap();
        let b = restart(a, &dir, "st_b");
        run(&b, src).unwrap();
        assert_eq!(b.read("mutonse.st_b.app.o.n"), Some(Value::Int(3)));
        for (from, to, want) in [
            ("K = 1 + 1", "K = 5", "access.readonly"),
            ("C = 3", "C = 4", "access.readonly"),
            ("D = 2 * 2", "D = 2 * 3", "access.readonly"),
            ("A = [1, 2]", "A = [1]", "access.readonly"),
            ("n:integer = 0", "n:string = \"\"", "type.mismatch"),
        ] {
            match run(&b, &src.replace(from, to)) {
                Err(crate::EngineError::Runtime(e)) => assert_eq!(e.code, want, "{to}: {e}"),
                other => panic!("{to}: {:?}", other.map(|o| o.stdout)),
            }
        }
        // A new definition of a func replaces the restored one.
        run(&b, "func f() { return 1; }").unwrap();
        let c = restart(b, &dir, "st_c");
        run(&c, "func f() { return 2; }\nvar r = f();").unwrap();
        assert_eq!(c.read("mutonse.st_c.app.r"), Some(Value::Int(2)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cannot_be_restored_is_left_alone() {
        let dir = temp_dir("broken");
        fs::create_dir_all(dir.join("libs")).unwrap();
        fs::write(dir.join("libs/mylib.mtn"), "public func lib_f() { return 7; }\n").unwrap();
        let a = engine("st_a");
        a.add_search_path(dir.join("libs"));
        repl(&a, "import mylib;\nvar x = 1;\nfunc g() { return lib_f(); }");
        let file = dir.join("s.bin");
        a.save_state(&file).unwrap();
        let good = fs::read(&file).unwrap();

        // Found in the directory it came from, although that is not a search path here.
        let b = engine("st_b");
        b.load_state(&file).unwrap();
        assert_eq!(repl(&b, "stdout << g();"), "7");

        fs::remove_dir_all(dir.join("libs")).unwrap();
        let mut bad_func = decode_state_payload(good.as_slice()).unwrap();
        bad_func.definitions[0].items[0].source = "func g() { return ; ; }}".into();
        let mut future = bad_func.clone();
        future.format_version = STATE_FORMAT_VERSION + 1;
        for (bytes, want) in [
            (good, "mylib"),
            (bad_func.encode_to_vec(), "definition of 'g'"),
            (future.encode_to_vec(), "format version"),
            (b"junk".to_vec(), "decode"),
        ] {
            fs::write(&file, &bytes).unwrap();
            let e = engine("st_e");
            let err = e.enable_state_file(&file).unwrap_err();
            assert!(err.contains(want), "{err}");
            assert!(e.snapshot().is_empty());
            drop(e); // must not save over the file
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_1_is_readable() {
        let dir = temp_dir("v1");
        let file = dir.join("s.bin");
        let old = pb::RootStateSnapshot {
            format_version: 1,
            engine_id: "old".into(),
            objects: vec![object_entry("mutonse.old.api.x".into(), &Value::Int(3), 2)],
            public_namespaces: vec!["mutonse.old.api".into()],
            ..Default::default()
        };
        fs::write(&file, old.encode_to_vec()).unwrap();
        let e = engine("st_new");
        assert_eq!(e.load_state(&file), Ok(1));
        assert_eq!(repl(&e, "stdout << api.x;"), "3");
        assert!(e.graph.read().unwrap().can_remote_put("mutonse.st_new.api.y"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deep_arrays_and_unnamed_scripts() {
        // Debug frames are large; the command line tools run on a 16 MB stack.
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let dir = temp_dir("deep");
                let mut deep = Value::array(vec![Value::str("a\"\n\\".to_string())]);
                for _ in 1..crate::value::MAX_VALUE_NESTING {
                    deep = Value::array(vec![deep]);
                }
                let entry = object_entry("x".into(), &deep, 0);
                let bytes = entry.encode_to_vec();
                let back = pb::PersistedObjectEntry::decode(bytes.as_slice()).unwrap();
                assert_eq!(entry_value(&back).unwrap(), deep);

                let a = engine("st_a");
                a.run_source("var x = 1;").unwrap();
                let b = restart(a, &dir, "st_b");
                b.run_source("var x = 2;").unwrap();
                assert_eq!(b.read("mutonse.st_b.script_1.x"), Some(Value::Int(1)));
                assert_eq!(b.read("mutonse.st_b.script_2.x"), Some(Value::Int(2)));
                let _ = fs::remove_dir_all(&dir);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn saved_definitions_keep_aliases_lines_and_origin() {
        let dir = temp_dir("defs");
        let a = engine("st_a");
        // `b` was bound to `muton.str` before `muton` itself became an alias of something else.
        repl(
            &a,
            "use muton.str as b;\nuse other.place as muton;\n\n  public unwarded func t(s) {\n  return b:trim(s) + 1 / 0;\n}",
        );
        repl(&a, "use muton.str as b;\nuse other.place as muton;\nfunc t2(s) { return b:trim(s); }");
        for (file, v) in [("one", 1), ("two", 2)] {
            fs::write(
                dir.join(format!("{file}.mtn")),
                format!("var v = {v};\nfunc same() {{ return v; }}\npublic get_{file} {{ func go() {{ return same(); }} }}"),
            )
            .unwrap();
            a.run_file(dir.join(format!("{file}.mtn"))).unwrap();
        }
        let current = a.funcs.read().unwrap().script_func_origins["same"].clone();
        let b = restart(a, &dir, "st_b");
        assert_eq!(repl(&b, "stdout << t2(\" z \");"), "z");
        match b.run_interactive("t(\"a\");") {
            Err(crate::EngineError::Runtime(e)) => assert_eq!(e.span.unwrap().line, 5, "{e}"),
            _ => panic!("expected an error"),
        }
        let reg = b.funcs.read().unwrap();
        assert_eq!(reg.script_func_origins["same"], current.replace("st_a", "st_b"));
        assert_eq!(reg.imported_funcs["same"].len(), 2);
        drop(reg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn envelope_roundtrip_and_corruption_detection() {
        let dir = temp_dir("env_crc");
        let file = dir.join("s.bin");
        let a = engine("st_crc");
        repl(&a, "var x = 42;\nvar msg = \"durable\";");
        a.save_state(&file).unwrap();
        let good = fs::read(&file).unwrap();
        assert!(good.starts_with(STATE_ENVELOPE_MAGIC));

        // 1. Single bit flip inside payload -> checksum mismatch, file untouched
        let mut flipped = good.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        fs::write(&file, &flipped).unwrap();
        let e1 = engine("st_crc_1");
        let err = e1.enable_state_file(&file).unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(e1.snapshot().is_empty());
        drop(e1);
        assert_eq!(fs::read(&file).unwrap(), flipped);

        // 2. Truncated envelope header -> truncated error
        let trunc_hdr = good[..STATE_ENVELOPE_HEADER_LEN - 2].to_vec();
        fs::write(&file, &trunc_hdr).unwrap();
        let err = engine("st_crc_2").load_state(&file).unwrap_err();
        assert!(err.contains("truncated"), "{err}");

        // 3. Truncated payload -> length mismatch
        let trunc_body = good[..good.len() - 2].to_vec();
        fs::write(&file, &trunc_body).unwrap();
        let err = engine("st_crc_3").load_state(&file).unwrap_err();
        assert!(err.contains("length mismatch"), "{err}");

        // 4. Trailing garbage -> length mismatch
        let mut trailing = good.clone();
        trailing.push(0xAA);
        fs::write(&file, &trailing).unwrap();
        let err = engine("st_crc_4").load_state(&file).unwrap_err();
        assert!(err.contains("length mismatch"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_overwrite_leaves_no_tmp_and_ignores_stale_tmp() {
        let dir = temp_dir("atomic_tmp");
        let file = dir.join("s.bin");
        let a = engine("st_atom");
        repl(&a, "var n = 1;");
        a.save_state(&file).unwrap();
        repl(&a, "n = 2;");
        a.save_state(&file).unwrap();

        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["s.bin".to_string()]);

        // Simulate a crashed save leaving a corrupt sibling temp file.
        let stale = dir.join(".s.bin.muton-tmp-99999-0");
        fs::write(&stale, b"partial-corrupt-data").unwrap();
        let b = engine("st_atom_2");
        b.load_state(&file).unwrap();
        assert_eq!(repl(&b, "stdout << n;"), "2");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_is_in_memory_only_and_save_state_persists() {
        let dir = temp_dir("commit_mem");
        let file = dir.join("s.bin");
        let a = engine("st_mem");
        repl(&a, "var v = 10;");
        a.save_state(&file).unwrap();
        let before = fs::read(&file).unwrap();

        let e = engine("st_mem_run");
        e.enable_state_file(&file).unwrap();
        repl(&e, "v = 99;");
        e.commit();
        // `commit()` only finalizes in-memory Undo history; disk snapshot is unchanged.
        assert_eq!(fs::read(&file).unwrap(), before);

        // Explicit `save_state()` durably persists the committed value.
        e.save_state(&file).unwrap();
        let after = engine("st_mem_after");
        after.load_state(&file).unwrap();
        assert_eq!(repl(&after, "stdout << v;"), "99");

        // Drop `e` before cleaning up so its Drop save doesn't recreate `file`.
        drop(e);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_raw_format_2_remains_readable_and_upgrades_on_save() {
        let dir = temp_dir("legacy_v2");
        let file = dir.join("s.bin");
        let raw = pb::RootStateSnapshot {
            format_version: STATE_FORMAT_VERSION,
            engine_id: "old2".into(),
            objects: vec![object_entry("mutonse.old2.repl.k".into(), &Value::Int(55), 0)],
            ..Default::default()
        }
        .encode_to_vec();
        assert!(!raw.starts_with(STATE_ENVELOPE_MAGIC));
        fs::write(&file, &raw).unwrap();

        let e = engine("st_v2_new");
        assert_eq!(e.load_state(&file), Ok(1));
        assert_eq!(repl(&e, "stdout << k;"), "55");
        e.save_state(&file).unwrap();
        let upgraded = fs::read(&file).unwrap();
        assert!(upgraded.starts_with(STATE_ENVELOPE_MAGIC));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_temp_files_are_removed_but_recent_and_foreign_ones_stay() {
        let dir = temp_dir("stale_tmp");
        let file = dir.join("s.bin");
        let a = engine("st_stale");
        repl(&a, "var n = 1;");
        a.save_state(&file).unwrap();

        let old = std::time::SystemTime::now() - STALE_TEMP_AGE * 2;
        let make = |name: &str, aged: bool| {
            let f = fs::File::create(dir.join(name)).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
            dir.join(name)
        };
        let stale = make(".s.bin.muton-tmp-1-0", true);
        let recent = make(".s.bin.muton-tmp-2-0", false);
        let other = make(".other.bin.muton-tmp-3-0", true);

        engine("st_stale_2").enable_state_file(&file).unwrap();
        assert!(!stale.exists() && recent.exists() && other.exists());
        make(".s.bin.muton-tmp-1-0", true);
        a.save_state(&file).unwrap();
        assert!(!stale.exists() && recent.exists() && other.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}

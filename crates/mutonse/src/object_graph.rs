use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use muton_lang::ast::{FuncDecl, Visibility};
use muton_lang::ir::IrProgram;

use crate::value::Value;

/// Default maximum number of Undo history nodes retained in `ObjectGraph` (ADR-027).
pub const DEFAULT_MAX_HISTORY: usize = 100;

/// Warn once when Undo history reaches this percentage of `max_history` (ADR-027).
pub const HISTORY_WARN_PERCENT: usize = 90;

/// `FuncRegistry` entries owned by a disposed boundary, kept so `:undo` can restore them fully.
#[derive(Debug, Clone, Default)]
pub struct DisposedBoundaryFuncs {
    pub module_funcs: HashMap<(String, String), FuncDecl>,
    pub module_func_origins: HashMap<(String, String), String>,
    pub script_funcs: HashMap<String, FuncDecl>,
    pub script_func_origins: HashMap<String, String>,
    pub script_symbols: HashMap<String, HashMap<String, Option<String>>>,
    pub loaded_includes: HashMap<String, String>,
    pub declared_boundaries: BTreeSet<String>,
    pub member_type_constraints: BTreeMap<String, String>,
    pub contract_protected_fields: BTreeMap<String, Option<String>>,
    pub engine_roots: BTreeSet<String>,
    pub shared_roots: BTreeSet<String>,
    pub boundary_irs: BTreeMap<String, IrProgram>,
}

/// Metadata & definitions removed when disposing a named boundary (ADR-027).
#[derive(Debug, Clone)]
pub struct DisposedBoundary {
    pub prefix: String,
    pub visibilities: BTreeMap<String, Visibility>,
    pub extensible_namespaces: BTreeSet<String>,
    pub shared_namespaces: BTreeSet<String>,
    pub const_paths: BTreeSet<String>,
    pub strict_paths: BTreeSet<String>,
    pub hlcs: BTreeMap<String, (u64, String)>,
    pub funcs: Box<DisposedBoundaryFuncs>,
}

/// Whether a path prefix is currently disposed, and when that disposal happened. The mark on the
/// nearest ancestor decides, so `a.b` can live again while the rest of `a` stays disposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifeMark {
    pub epoch: u64,
    pub dead: bool,
}

/// A single versioned node in the Object Graph (Undo/Redo history).
#[derive(Debug, Clone)]
pub struct GraphNode {
    pub id: usize,
    pub parent: Option<usize>,
    pub label: String,
    pub snapshot: Arc<BTreeMap<String, Value>>,
    pub frozen_paths: Arc<BTreeSet<String>>,
    /// Present only on nodes created by boundary disposal so Undo/Redo restores metadata & funcs.
    pub disposed: Option<DisposedBoundary>,
    /// Disposal marks of this version, so Undo/Redo switches them together with the values.
    pub life_marks: Arc<BTreeMap<String, LifeMark>>,
}

impl GraphNode {
    /// Mark on `path` or its nearest marked ancestor.
    fn nearest_mark(&self, path: &str) -> Option<(&str, LifeMark)> {
        if self.life_marks.is_empty() {
            return None;
        }
        let mut cur = path;
        loop {
            if let Some((prefix, mark)) = self.life_marks.get_key_value(cur) {
                return Some((prefix.as_str(), *mark));
            }
            cur = cur.rsplit_once('.')?.0;
        }
    }

    fn is_disposed(&self, path: &str) -> bool {
        self.nearest_mark(path).is_some_and(|(_, m)| m.dead)
    }

    /// Drop every value, freeze flag and mark under `prefix`, then record `mark` on it.
    fn clear_boundary(&mut self, prefix: &str, mark: LifeMark) {
        let inside = |p: &str| ObjectGraph::matches_prefix(p, prefix);
        if self.snapshot.keys().any(|k| inside(k)) {
            Arc::make_mut(&mut self.snapshot).retain(|k, _| !inside(k));
        }
        if self.frozen_paths.iter().any(|p| inside(p)) {
            Arc::make_mut(&mut self.frozen_paths).retain(|p| !inside(p));
        }
        let marks = Arc::make_mut(&mut self.life_marks);
        marks.retain(|p, _| !inside(p));
        marks.insert(prefix.to_string(), mark);
    }
}

/// A disposed boundary that is being created again under the same name.
struct Revival {
    dead_prefix: String,
    live_path: String,
    epoch: u64,
}

/// Object Graph maintaining pre/post-execution snapshots for Undo/Redo and `commit`.
#[derive(Debug, Clone)]
pub struct ObjectGraph {
    nodes: Vec<GraphNode>,
    cursor: usize,
    next_id: usize,
    path_visibility: BTreeMap<String, Visibility>,
    extensible_namespaces: BTreeSet<String>,
    shared_namespaces: BTreeSet<String>,
    const_paths: Arc<BTreeSet<String>>,
    /// Variables declared with `strict var` (ADR-018: exclusive lock on both reads and writes).
    strict_paths: Arc<BTreeSet<String>>,
    /// Per-path latest `(hlc, origin_engine_id)` for deterministic LWW conflict resolution.
    path_hlc: BTreeMap<String, (u64, String)>,
    /// Active transaction savepoint indices into `nodes` (adjusted automatically on trim).
    tx_stack: Vec<usize>,
    /// Maximum number of retained history nodes (`None` = unlimited, ADR-027).
    max_history: Option<usize>,
    /// Whether the 90% warning has already fired for the current high-water episode.
    history_warned_90: bool,
    /// Whether the trim warning has already fired for the current cap episode.
    history_trimmed_warned: bool,
    /// Warnings generated by history threshold/trim transitions awaiting delivery.
    pending_warnings: Vec<String>,
    /// Number of disposals so far. A run that started at an earlier count is stale for them (ADR-027).
    disposal_epoch: u64,
}

impl Default for ObjectGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl ObjectGraph {
    pub fn new() -> Self {
        let root = GraphNode {
            id: 0,
            parent: None,
            label: "root".to_string(),
            snapshot: Arc::new(BTreeMap::new()),
            frozen_paths: Arc::new(BTreeSet::new()),
            disposed: None,
            life_marks: Arc::new(BTreeMap::new()),
        };
        Self {
            nodes: vec![root],
            cursor: 0,
            next_id: 1,
            path_visibility: BTreeMap::new(),
            extensible_namespaces: BTreeSet::new(),
            shared_namespaces: BTreeSet::new(),
            const_paths: Arc::new(BTreeSet::new()),
            strict_paths: Arc::new(BTreeSet::new()),
            path_hlc: BTreeMap::new(),
            tx_stack: Vec::new(),
            max_history: Some(DEFAULT_MAX_HISTORY),
            history_warned_90: false,
            history_trimmed_warned: false,
            pending_warnings: Vec::new(),
            disposal_epoch: 0,
        }
    }

    pub fn set_max_history(&mut self, max_history: Option<usize>) {
        self.max_history = max_history;
        self.enforce_history_limit();
    }

    pub fn max_history(&self) -> Option<usize> {
        self.max_history
    }

    pub fn take_history_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_warnings)
    }

    pub fn has_active_transaction(&self) -> bool {
        !self.tx_stack.is_empty()
    }

    /// Push a transaction savepoint and return the new nesting depth.
    pub fn begin_transaction(&mut self) -> usize {
        self.tx_stack.push(self.cursor);
        self.tx_stack.len()
    }

    /// Roll back to the most recent transaction savepoint.
    pub fn rollback_transaction(&mut self) -> bool {
        self.rollback_transaction_with_disposals().0
    }

    /// Roll back to the most recent transaction savepoint, returning any disposal records
    /// being rolled back (in reverse chronological order) so `FuncRegistry` can be restored.
    pub fn rollback_transaction_with_disposals(&mut self) -> (bool, Vec<DisposedBoundary>) {
        match self.tx_stack.pop() {
            Some(sp) if sp < self.nodes.len() => {
                let to_undo: Vec<DisposedBoundary> = self.nodes[sp + 1..]
                    .iter()
                    .rev()
                    .filter_map(|n| n.disposed.clone())
                    .collect();
                let ok = self.rollback_to(sp);
                (ok, to_undo)
            }
            Some(_) => (false, Vec::new()),
            None => (false, Vec::new()),
        }
    }

    /// True if `path` belongs to a boundary that is currently disposed.
    pub fn is_disposed(&self, path: &str) -> bool {
        self.current_node().is_disposed(path)
    }

    /// Point in the order of disposals, to be taken when a run starts (see `disposed_after`).
    pub fn disposal_epoch(&self) -> u64 {
        self.disposal_epoch
    }

    /// True if `path` was disposed after `epoch`: a run that started before the disposal must not
    /// write to it, even if another run has created the same name again.
    pub fn disposed_after(&self, path: &str, epoch: u64) -> bool {
        self.current_node()
            .nearest_mark(path)
            .is_some_and(|(_, m)| m.epoch > epoch)
    }

    /// Start a new generation of a disposed boundary that is declared again without any value.
    pub fn revive_boundary(&mut self, path: &str, keep_history: bool) {
        let Some((dead_prefix, mark)) = self.current_node().nearest_mark(path) else {
            return;
        };
        if !mark.dead {
            return;
        }
        let revival = Revival {
            dead_prefix: dead_prefix.to_string(),
            live_path: path.to_string(),
            epoch: mark.epoch,
        };
        if keep_history {
            let cursor = self.cursor;
            Self::apply_revivals(&mut self.nodes[cursor], &[revival]);
        } else {
            for node in &mut self.nodes {
                Self::apply_revivals(node, std::slice::from_ref(&revival));
            }
        }
    }

    /// Disposed boundaries that writing `changes` creates again. The object that holds the written
    /// member lives again, not its siblings.
    fn revivals_for(&self, changes: &BTreeMap<String, Value>) -> Vec<Revival> {
        let node = self.current_node();
        let mut out: Vec<Revival> = Vec::new();
        for key in changes.keys() {
            let Some((dead_prefix, mark)) = node.nearest_mark(key).filter(|(_, m)| m.dead) else {
                continue;
            };
            let live_path = match key.rsplit_once('.') {
                Some((parent, _)) if key != dead_prefix => parent,
                _ => key.as_str(),
            };
            if !out.iter().any(|r| r.live_path == live_path) {
                out.push(Revival {
                    dead_prefix: dead_prefix.to_string(),
                    live_path: live_path.to_string(),
                    epoch: mark.epoch,
                });
            }
        }
        out
    }

    /// Apply revivals to one version. A version from before the disposal loses the old generation,
    /// so Undo cannot mix it into the new one.
    fn apply_revivals(node: &mut GraphNode, revivals: &[Revival]) {
        for r in revivals {
            let same_disposal = node
                .nearest_mark(&r.live_path)
                .is_some_and(|(_, m)| m.epoch == r.epoch);
            if !same_disposal {
                node.clear_boundary(
                    &r.dead_prefix,
                    LifeMark {
                        epoch: r.epoch,
                        dead: true,
                    },
                );
            }
            Arc::make_mut(&mut node.life_marks).insert(
                r.live_path.clone(),
                LifeMark {
                    epoch: r.epoch,
                    dead: false,
                },
            );
        }
    }

    /// Check whether `path` is equal to `prefix` or a descendant (`prefix.*`).
    fn matches_prefix(path: &str, prefix: &str) -> bool {
        if path == prefix {
            return true;
        }
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.'))
    }

    /// Compute the deterministic 64-bit content hash (ETag) for `path`'s current state.
    pub fn etag(&self, path: &str) -> u64 {
        crate::hlc::compute_etag(self.read(path), self.is_frozen(path))
    }

    /// Return the latest HLC timestamp recorded for `path`, or 0 if unset.
    pub fn hlc_of(&self, path: &str) -> u64 {
        self.path_hlc.get(path).map(|(h, _)| *h).unwrap_or(0)
    }

    /// Record the `(hlc, origin_engine_id)` for `path`.
    pub fn record_hlc(&mut self, path: impl Into<String>, hlc: u64, origin: impl Into<String>) {
        if hlc > 0 {
            self.path_hlc.insert(path.into(), (hlc, origin.into()));
        }
    }

    /// Returns `true` if a remote update `(remote_hlc, origin)` should overwrite `path` under LWW.
    /// When `remote_hlc == 0` (legacy / untimestamped client), always accepts.
    pub fn should_accept_remote(&self, path: &str, remote_hlc: u64, origin: &str) -> bool {
        if remote_hlc == 0 {
            return true;
        }
        match self.path_hlc.get(path) {
            Some((cur_hlc, cur_origin)) => {
                crate::hlc::is_newer(remote_hlc, origin, *cur_hlc, cur_origin)
            }
            None => true,
        }
    }

    /// Mark a namespace as a unified `public shared` namespace synced across joined engines
    /// without `mutonse.<id>.` prefix.
    pub fn mark_shared_namespace(&mut self, ns: impl Into<String>) {
        let ns = ns.into();
        self.extensible_namespaces.insert(ns.clone());
        self.shared_namespaces.insert(ns);
    }

    pub fn shared_namespaces(&self) -> &BTreeSet<String> {
        &self.shared_namespaces
    }

    /// True until something is attached.
    pub fn is_pristine(&self) -> bool {
        self.nodes.len() == 1 && self.current_node().snapshot.is_empty()
    }

    /// Freeze paths read from a state file, as part of the restored version.
    pub fn freeze_restored(&mut self, paths: Vec<String>) {
        Arc::make_mut(&mut self.nodes[self.cursor].frozen_paths).extend(paths);
    }

    pub fn is_shared(&self, path: &str) -> bool {
        path_or_ancestor_in(&self.shared_namespaces, path)
    }

    pub fn mark_const(&mut self, path: impl Into<String>) {
        Arc::make_mut(&mut self.const_paths).insert(path.into());
    }

    pub fn is_const(&self, path: &str) -> bool {
        path_or_ancestor_in(&self.const_paths, path)
    }

    pub fn const_paths(&self) -> BTreeSet<String> {
        (*self.const_paths).clone()
    }

    /// O(1) shared snapshot of `const` paths (CoW via `Arc`).
    pub fn const_paths_arc(&self) -> Arc<BTreeSet<String>> {
        Arc::clone(&self.const_paths)
    }

    pub fn mark_strict(&mut self, path: impl Into<String>) {
        Arc::make_mut(&mut self.strict_paths).insert(path.into());
    }

    pub fn is_strict(&self, path: &str) -> bool {
        self.strict_paths.contains(path)
    }

    pub fn strict_paths(&self) -> BTreeSet<String> {
        (*self.strict_paths).clone()
    }

    /// O(1) shared snapshot of `strict` paths (CoW via `Arc`).
    pub fn strict_paths_arc(&self) -> Arc<BTreeSet<String>> {
        Arc::clone(&self.strict_paths)
    }

    pub fn frozen_paths(&self) -> BTreeSet<String> {
        (*self.current_node().frozen_paths).clone()
    }

    /// O(1) shared snapshot of `frozen` paths (CoW via `Arc`).
    pub fn frozen_paths_arc(&self) -> Arc<BTreeSet<String>> {
        Arc::clone(&self.current_node().frozen_paths)
    }

    pub fn is_frozen(&self, path: &str) -> bool {
        path_or_ancestor_in(&self.current_node().frozen_paths, path)
    }

    pub fn set_visibility(&mut self, path: impl Into<String>, vis: Visibility) {
        let path = path.into();
        if vis == Visibility::Private {
            self.path_visibility.remove(&path);
        } else {
            self.path_visibility.insert(path, vis);
        }
    }

    pub fn mark_public(&mut self, path: impl Into<String>) {
        self.set_visibility(path, Visibility::Public);
    }

    /// Only `public` namespaces allow remote engines to extend them with new variables.
    /// `protected` namespaces expose existing data but forbid remote extension.
    pub fn mark_public_namespace(&mut self, ns: impl Into<String>) {
        self.extensible_namespaces.insert(ns.into());
    }

    pub fn visibility(&self, path: &str) -> Visibility {
        self.path_visibility
            .get(path)
            .copied()
            .unwrap_or(Visibility::Private)
    }

    pub fn is_public(&self, path: &str) -> bool {
        self.visibility(path) == Visibility::Public
    }

    pub fn is_remotely_accessible(&self, path: &str) -> bool {
        matches!(
            self.visibility(path),
            Visibility::Public | Visibility::Protected
        )
    }

    /// Returns `true` if a remote engine may write `path`:
    /// - Existing `public` or `protected` variable -> allowed (data access)
    /// - New variable inside a `public` namespace -> allowed (object extension)
    /// - New variable inside a `protected` or `private` namespace -> forbidden
    pub fn can_remote_put(&self, path: &str) -> bool {
        if self.is_const(path) || self.is_frozen(path) {
            return false;
        }
        if self.is_remotely_accessible(path) {
            return true;
        }
        let mut cur = path;
        while let Some((parent, _)) = cur.rsplit_once('.') {
            if self.extensible_namespaces.contains(parent) {
                return true;
            }
            cur = parent;
        }
        false
    }

    /// Return all remotely accessible (`public` and `protected`) objects (optionally filtered by prefix).
    pub fn public_snapshot(&self, prefix: &str) -> BTreeMap<String, Value> {
        let cur = &self.current_node().snapshot;
        let prefix_dot = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}.")
        };
        self.path_visibility
            .iter()
            .filter(|(_, vis)| matches!(vis, Visibility::Public | Visibility::Protected))
            .map(|(p, _)| p)
            .filter(|p| prefix.is_empty() || *p == prefix || p.starts_with(&prefix_dot))
            .filter_map(|p| cur.get(p).map(|v| (p.clone(), v.clone())))
            .collect()
    }

    pub fn current_node(&self) -> &GraphNode {
        &self.nodes[self.cursor]
    }

    pub fn history_len(&self) -> usize {
        self.nodes.len()
    }

    /// Non-blocking snapshot read of an object path.
    pub fn read(&self, path: &str) -> Option<&Value> {
        self.current_node().snapshot.get(path)
    }

    /// Clone current memory state for isolated block execution (Step 4).
    pub fn clone_working_copy(&self) -> BTreeMap<String, Value> {
        (*self.current_node().snapshot).clone()
    }

    /// O(1) shared CoW snapshot of the current Object Graph state (ADR-027 / Track 3).
    pub fn snapshot_arc(&self) -> Arc<BTreeMap<String, Value>> {
        Arc::clone(&self.current_node().snapshot)
    }

    /// Attach block outputs to the Object Graph, creating a new version node (Step 6).
    pub fn attach(&mut self, label: impl Into<String>, changes: BTreeMap<String, Value>) -> usize {
        self.attach_with_deletes(label, changes, BTreeSet::new())
    }

    /// Attach block outputs and deletions to the Object Graph, creating a new version node.
    pub fn attach_with_deletes(
        &mut self,
        label: impl Into<String>,
        changes: BTreeMap<String, Value>,
        deletes: BTreeSet<String>,
    ) -> usize {
        let frozen = self.frozen_paths();
        self.attach_full(label, changes, deletes, frozen)
    }

    /// Remove all entries equal to `prefix` or starting with `prefix.` (used when a remote peer leaves).
    /// Returns the number of removed object paths.
    pub fn remove_prefix(&mut self, prefix: &str) -> usize {
        let prefix_dot = format!("{prefix}.");
        let deletes: BTreeSet<String> = self
            .current_node()
            .snapshot
            .keys()
            .filter(|k| *k == prefix || k.starts_with(&prefix_dot))
            .cloned()
            .collect();
        let count = deletes.len();
        if count > 0 {
            for k in &deletes {
                self.path_visibility.remove(k);
                self.path_hlc.remove(k);
            }
            let mut frozen = self.frozen_paths();
            frozen.retain(|p| p != prefix && !p.starts_with(&prefix_dot));
            self.attach_full(format!("peer_leave:{prefix}"), BTreeMap::new(), deletes, frozen);
        }
        count
    }

    /// Attach block outputs, deletions, and updated frozen-path set to the Object Graph.
    pub fn attach_full(
        &mut self,
        label: impl Into<String>,
        changes: BTreeMap<String, Value>,
        deletes: BTreeSet<String>,
        frozen_paths: BTreeSet<String>,
    ) -> usize {
        self.attach_full_with_history(label, changes, deletes, frozen_paths, true)
    }

    /// Attach changes either as a new Undo history node (`keep_history = true`) or, for runs that
    /// do not belong to the REPL history, to every retained version, so that `:undo` / `:redo`
    /// never roll them back (ADR-017, ADR-027). An active transaction always records a node.
    pub fn attach_full_with_history(
        &mut self,
        label: impl Into<String>,
        changes: BTreeMap<String, Value>,
        deletes: BTreeSet<String>,
        frozen_paths: BTreeSet<String>,
        keep_history: bool,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;

        let revivals = self.revivals_for(&changes);

        if !keep_history && self.tx_stack.is_empty() {
            self.apply_outside_history(changes, deletes, frozen_paths, &revivals);
            if let [only] = self.nodes.as_mut_slice() {
                only.label = label.into();
                only.id = id;
            }
            return id;
        }

        // If we undid earlier, discard redo branch beyond cursor
        if self.cursor + 1 < self.nodes.len() {
            self.nodes.truncate(self.cursor + 1);
        }

        let mut next_snapshot = Arc::clone(&self.current_node().snapshot);
        if !deletes.is_empty() || !changes.is_empty() {
            let snap = Arc::make_mut(&mut next_snapshot);
            for del in deletes {
                snap.remove(&del);
            }
            for (k, v) in changes {
                snap.insert(k, v);
            }
        }

        let next_frozen = if *self.current_node().frozen_paths == frozen_paths {
            Arc::clone(&self.current_node().frozen_paths)
        } else {
            Arc::new(frozen_paths)
        };

        let next_marks = Arc::clone(&self.current_node().life_marks);
        let parent = Some(self.current_node().id);

        self.nodes.push(GraphNode {
            id,
            parent,
            label: label.into(),
            snapshot: next_snapshot,
            frozen_paths: next_frozen,
            disposed: None,
            life_marks: next_marks,
        });
        self.cursor = self.nodes.len() - 1;
        let cursor = self.cursor;
        Self::apply_revivals(&mut self.nodes[cursor], &revivals);
        self.enforce_history_limit();
        id
    }

    /// Write a confirmed change into every retained version (see `attach_full_with_history`).
    fn apply_outside_history(
        &mut self,
        changes: BTreeMap<String, Value>,
        deletes: BTreeSet<String>,
        frozen_paths: BTreeSet<String>,
        revivals: &[Revival],
    ) {
        let current_frozen = Arc::clone(&self.current_node().frozen_paths);
        let frozen: Vec<&String> = frozen_paths.difference(&current_frozen).collect();
        let unfrozen: Vec<&String> = current_frozen.difference(&frozen_paths).collect();
        let revived: BTreeSet<&str> = revivals.iter().map(|r| r.dead_prefix.as_str()).collect();

        for node in &mut self.nodes {
            Self::apply_revivals(node, revivals);
            // The old generation is gone for good, so Undo has no definitions to bring back.
            if node
                .disposed
                .as_ref()
                .is_some_and(|d| revived.contains(d.prefix.as_str()))
            {
                node.disposed = None;
            }
            // A redo version may have disposed what the selected version still holds.
            let writes: Vec<(&String, &Value)> = changes
                .iter()
                .filter(|(k, _)| !node.is_disposed(k))
                .collect();
            if !writes.is_empty() || deletes.iter().any(|d| node.snapshot.contains_key(d)) {
                let snap = Arc::make_mut(&mut node.snapshot);
                for del in &deletes {
                    snap.remove(del);
                }
                for (k, v) in writes {
                    snap.insert(k.clone(), v.clone());
                }
            }
            if !frozen.is_empty() || !unfrozen.is_empty() {
                let add: Vec<String> = frozen
                    .iter()
                    .filter(|p| !node.is_disposed(p))
                    .map(|p| (*p).clone())
                    .collect();
                let set = Arc::make_mut(&mut node.frozen_paths);
                set.extend(add);
                for p in &unfrozen {
                    set.remove(*p);
                }
            }
        }
    }

    /// Enforce `max_history`, emit 90% warning once per episode, and trim oldest nodes
    /// without violating any active transaction savepoint or `cursor`.
    fn enforce_history_limit(&mut self) {
        let Some(limit) = self.max_history else {
            self.history_warned_90 = false;
            self.history_trimmed_warned = false;
            return;
        };
        if limit == 0 {
            return;
        }

        let warn_at = ((limit * HISTORY_WARN_PERCENT) / 100).max(1);
        if self.nodes.len() > limit {
            let want_drop = self.nodes.len() - limit;
            let pin = self
                .tx_stack
                .iter()
                .copied()
                .min()
                .unwrap_or(self.cursor)
                .min(self.cursor);
            let drop_count = want_drop.min(pin);
            if drop_count > 0 {
                self.nodes.drain(0..drop_count);
                self.cursor -= drop_count;
                for sp in &mut self.tx_stack {
                    *sp -= drop_count;
                }
                self.nodes[0].parent = None;
                if !self.history_trimmed_warned {
                    self.pending_warnings.push(format!(
                        "warning: undo history reached limit ({limit}); trimmed {drop_count} oldest node(s) (use :commit to free history)"
                    ));
                    self.history_trimmed_warned = true;
                }
            }
        } else {
            self.history_trimmed_warned = false;
        }

        if self.nodes.len() >= warn_at {
            if !self.history_warned_90 {
                let pct = (self.nodes.len() * 100) / limit;
                self.pending_warnings.push(format!(
                    "warning: undo history is at {}/{limit} ({pct}%); consider running :commit",
                    self.nodes.len()
                ));
                self.history_warned_90 = true;
            }
        } else {
            self.history_warned_90 = false;
        }
    }

    /// Refresh warning flags after `commit` or `rollback_to` shrinks history.
    fn update_warning_flags(&mut self) {
        let Some(limit) = self.max_history else {
            self.history_warned_90 = false;
            self.history_trimmed_warned = false;
            return;
        };
        if limit == 0 {
            return;
        }
        let warn_at = ((limit * HISTORY_WARN_PERCENT) / 100).max(1);
        if self.nodes.len() < warn_at {
            self.history_warned_90 = false;
        }
        if self.nodes.len() < limit {
            self.history_trimmed_warned = false;
        }
    }

    /// Dispose an entire named boundary, recording removed attributes & `funcs` on a new
    /// history node so `:undo` / `:redo` toggle the boundary cleanly (ADR-027).
    /// Returns the number of removed values.
    pub fn record_disposal(&mut self, prefix: &str, funcs: DisposedBoundaryFuncs) -> usize {
        let mut next_snapshot = Arc::clone(&self.current_node().snapshot);
        let snap_mut = Arc::make_mut(&mut next_snapshot);
        let before = snap_mut.len();
        snap_mut.retain(|k, _| !Self::matches_prefix(k, prefix));
        let removed_count = before - snap_mut.len();

        let mut frozen_paths = Arc::clone(&self.current_node().frozen_paths);
        if frozen_paths.iter().any(|p| Self::matches_prefix(p, prefix)) {
            Arc::make_mut(&mut frozen_paths).retain(|p| !Self::matches_prefix(p, prefix));
        }

        let mut visibilities = BTreeMap::new();
        self.path_visibility.retain(|k, v| {
            if Self::matches_prefix(k, prefix) {
                visibilities.insert(k.clone(), *v);
                false
            } else {
                true
            }
        });
        let mut extensible_namespaces = BTreeSet::new();
        self.extensible_namespaces.retain(|k| {
            if Self::matches_prefix(k, prefix) {
                extensible_namespaces.insert(k.clone());
                false
            } else {
                true
            }
        });
        let mut shared_namespaces = BTreeSet::new();
        self.shared_namespaces.retain(|k| {
            if Self::matches_prefix(k, prefix) {
                shared_namespaces.insert(k.clone());
                false
            } else {
                true
            }
        });
        let mut const_paths = BTreeSet::new();
        Arc::make_mut(&mut self.const_paths).retain(|k| {
            if Self::matches_prefix(k, prefix) {
                const_paths.insert(k.clone());
                false
            } else {
                true
            }
        });
        let mut strict_paths = BTreeSet::new();
        Arc::make_mut(&mut self.strict_paths).retain(|k| {
            if Self::matches_prefix(k, prefix) {
                strict_paths.insert(k.clone());
                false
            } else {
                true
            }
        });
        let mut hlcs = BTreeMap::new();
        self.path_hlc.retain(|k, v| {
            if Self::matches_prefix(k, prefix) {
                hlcs.insert(k.clone(), v.clone());
                false
            } else {
                true
            }
        });

        self.disposal_epoch += 1;
        let mut life_marks = (*self.current_node().life_marks).clone();
        life_marks.retain(|p, _| !Self::matches_prefix(p, prefix));
        life_marks.insert(
            prefix.to_string(),
            LifeMark {
                epoch: self.disposal_epoch,
                dead: true,
            },
        );

        if self.cursor + 1 < self.nodes.len() {
            self.nodes.truncate(self.cursor + 1);
        }
        let id = self.next_id;
        self.next_id += 1;
        let parent = Some(self.current_node().id);
        self.nodes.push(GraphNode {
            id,
            parent,
            label: format!("dispose:{prefix}"),
            snapshot: next_snapshot,
            frozen_paths,
            disposed: Some(DisposedBoundary {
                prefix: prefix.to_string(),
                visibilities,
                extensible_namespaces,
                shared_namespaces,
                const_paths,
                strict_paths,
                hlcs,
                funcs: Box::new(funcs),
            }),
            life_marks: Arc::new(life_marks),
        });
        self.cursor = self.nodes.len() - 1;
        self.enforce_history_limit();
        removed_count
    }

    fn apply_disposed_restore(&mut self, d: &DisposedBoundary) {
        self.path_visibility.extend(d.visibilities.clone());
        self.extensible_namespaces
            .extend(d.extensible_namespaces.clone());
        self.shared_namespaces.extend(d.shared_namespaces.clone());
        Arc::make_mut(&mut self.const_paths).extend(d.const_paths.clone());
        Arc::make_mut(&mut self.strict_paths).extend(d.strict_paths.clone());
        self.path_hlc.extend(d.hlcs.clone());
    }

    fn apply_disposed_remove(&mut self, d: &DisposedBoundary) {
        self.path_visibility
            .retain(|k, _| !Self::matches_prefix(k, &d.prefix));
        self.extensible_namespaces
            .retain(|k| !Self::matches_prefix(k, &d.prefix));
        self.shared_namespaces
            .retain(|k| !Self::matches_prefix(k, &d.prefix));
        Arc::make_mut(&mut self.const_paths)
            .retain(|k| !Self::matches_prefix(k, &d.prefix));
        Arc::make_mut(&mut self.strict_paths)
            .retain(|k| !Self::matches_prefix(k, &d.prefix));
        self.path_hlc
            .retain(|k, _| !Self::matches_prefix(k, &d.prefix));
    }

    /// Redoing a disposal is a new disposal for the runs that are in progress now.
    fn renew_disposal(&mut self, prefix: &str) {
        let Some(old) = self.current_node().life_marks.get(prefix).map(|m| m.epoch) else {
            return;
        };
        self.disposal_epoch += 1;
        for node in &mut self.nodes[self.cursor..] {
            for mark in Arc::make_mut(&mut node.life_marks).values_mut() {
                if mark.epoch == old {
                    mark.epoch = self.disposal_epoch;
                }
            }
        }
    }

    /// Step back one version in the Undo buffer.
    pub fn undo(&mut self) -> bool {
        self.undo_with_disposal().0
    }

    /// Step back one version, returning any disposed boundary whose `FuncRegistry` entries
    /// must be restored by the engine.
    pub fn undo_with_disposal(&mut self) -> (bool, Option<DisposedBoundary>) {
        if self.cursor > 0 {
            let disposed = self.nodes[self.cursor].disposed.clone();
            if let Some(ref d) = disposed {
                self.apply_disposed_restore(d);
            }
            self.cursor -= 1;
            (true, disposed)
        } else {
            (false, None)
        }
    }

    /// Step forward one version in the Redo buffer.
    pub fn redo(&mut self) -> bool {
        self.redo_with_disposal().0
    }

    /// Step forward one version, returning any boundary prefix re-disposed on this node.
    pub fn redo_with_disposal(&mut self) -> (bool, Option<String>) {
        if self.cursor + 1 < self.nodes.len() {
            self.cursor += 1;
            let disposed = self.nodes[self.cursor].disposed.clone();
            let prefix = disposed.as_ref().map(|d| d.prefix.clone());
            if let Some(ref d) = disposed {
                self.apply_disposed_remove(d);
                self.renew_disposal(&d.prefix);
            }
            (true, prefix)
        } else {
            (false, None)
        }
    }

    /// Finalize the current snapshot as the new root and discard all Undo/Redo buffers.
    pub fn commit(&mut self) {
        let committed = GraphNode {
            id: self.current_node().id,
            parent: None,
            label: "committed".to_string(),
            snapshot: Arc::clone(&self.current_node().snapshot),
            frozen_paths: Arc::clone(&self.current_node().frozen_paths),
            disposed: None,
            life_marks: Arc::clone(&self.current_node().life_marks),
        };
        self.nodes = vec![committed];
        self.cursor = 0;
        self.tx_stack.clear();
        self.update_warning_flags();
    }

    /// Return a cloned snapshot of all objects at the current cursor.
    pub fn snapshot(&self) -> BTreeMap<String, Value> {
        (*self.current_node().snapshot).clone()
    }

    /// Return `(node_id, label, is_current)` for every node in the history buffer.
    pub fn history_summary(&self) -> Vec<(usize, String, bool)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(idx, n)| (n.id, n.label.clone(), idx == self.cursor))
            .collect()
    }

    /// Return the current cursor index (used as a transaction savepoint).
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Roll back to a previously saved cursor index (truncating newer nodes).
    pub fn rollback_to(&mut self, savepoint: usize) -> bool {
        if savepoint < self.nodes.len() {
            // Restore attributes for any disposal nodes being rolled back.
            let to_undo: Vec<DisposedBoundary> = self.nodes[savepoint + 1..]
                .iter()
                .rev()
                .filter_map(|n| n.disposed.clone())
                .collect();
            for d in &to_undo {
                self.apply_disposed_restore(d);
            }
            self.nodes.truncate(savepoint + 1);
            self.cursor = savepoint;
            self.update_warning_flags();
            true
        } else {
            false
        }
    }

    /// Remove temporary script-scoped variables after script execution completes.
    pub fn drop_prefix(&mut self, prefix: &str) {
        self.purge_prefix_everywhere(prefix);
    }

    /// Completely purge all values, attributes, and frozen flags for `prefix` and `prefix.*`
    /// across every history node without pushing an Undo node (used by `--oneshot` cleanup).
    pub fn purge_prefix_everywhere(&mut self, prefix: &str) -> usize {
        let mut removed = 0;
        for (idx, node) in self.nodes.iter_mut().enumerate() {
            if node.snapshot.keys().any(|k| Self::matches_prefix(k, prefix)) {
                let snap = Arc::make_mut(&mut node.snapshot);
                let before = snap.len();
                snap.retain(|k, _| !Self::matches_prefix(k, prefix));
                if idx == self.cursor {
                    removed = before - snap.len();
                }
            }
            if node
                .frozen_paths
                .iter()
                .any(|p| Self::matches_prefix(p, prefix))
            {
                Arc::make_mut(&mut node.frozen_paths).retain(|p| !Self::matches_prefix(p, prefix));
            }
        }
        self.path_visibility
            .retain(|k, _| !Self::matches_prefix(k, prefix));
        self.extensible_namespaces
            .retain(|k| !Self::matches_prefix(k, prefix));
        self.shared_namespaces
            .retain(|k| !Self::matches_prefix(k, prefix));
        if self.const_paths.iter().any(|k| Self::matches_prefix(k, prefix)) {
            Arc::make_mut(&mut self.const_paths).retain(|k| !Self::matches_prefix(k, prefix));
        }
        if self.strict_paths.iter().any(|k| Self::matches_prefix(k, prefix)) {
            Arc::make_mut(&mut self.strict_paths).retain(|k| !Self::matches_prefix(k, prefix));
        }
        self.path_hlc
            .retain(|k, _| !Self::matches_prefix(k, prefix));
        removed
    }

    /// Return all `public` (remotely extensible) namespace paths.
    pub fn public_namespaces(&self) -> Vec<String> {
        self.extensible_namespaces.iter().cloned().collect()
    }

    /// Restore persisted root object state (values, visibility, and public namespaces).
    pub fn restore_state(
        &mut self,
        objects: Vec<(String, Value, Visibility)>,
        public_namespaces: Vec<String>,
    ) -> usize {
        let count = objects.len();
        let mut changes = BTreeMap::new();
        for (path, val, vis) in objects {
            self.set_visibility(path.clone(), vis);
            changes.insert(path, val);
        }
        for ns in public_namespaces {
            self.mark_public_namespace(ns);
        }
        if !changes.is_empty() {
            if self.is_pristine() {
                self.nodes[0].label = "restored_root".to_string();
                self.nodes[0].snapshot = Arc::new(changes);
            } else {
                self.attach("restored", changes);
            }
        }
        count
    }
}

pub fn path_or_ancestor_in(set: &BTreeSet<String>, path: &str) -> bool {
    if set.contains(path) {
        return true;
    }
    let mut cur = path;
    while let Some((parent, _)) = cur.rsplit_once('.') {
        if set.contains(parent) {
            return true;
        }
        cur = parent;
    }
    false
}

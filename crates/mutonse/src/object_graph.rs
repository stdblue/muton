use std::collections::{BTreeMap, BTreeSet};

use muton_lang::ast::Visibility;

use crate::value::Value;

/// A single versioned node in the Object Graph (Undo/Redo history).
#[derive(Debug, Clone)]
pub struct GraphNode {
    pub id: usize,
    pub parent: Option<usize>,
    pub label: String,
    pub snapshot: BTreeMap<String, Value>,
    pub frozen_paths: BTreeSet<String>,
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
    const_paths: BTreeSet<String>,
    /// Variables declared with `strict var` (ADR-018: exclusive lock on both reads and writes).
    strict_paths: BTreeSet<String>,
    /// Per-path latest `(hlc, origin_engine_id)` for deterministic LWW conflict resolution.
    path_hlc: BTreeMap<String, (u64, String)>,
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
            snapshot: BTreeMap::new(),
            frozen_paths: BTreeSet::new(),
        };
        Self {
            nodes: vec![root],
            cursor: 0,
            next_id: 1,
            path_visibility: BTreeMap::new(),
            extensible_namespaces: BTreeSet::new(),
            shared_namespaces: BTreeSet::new(),
            const_paths: BTreeSet::new(),
            strict_paths: BTreeSet::new(),
            path_hlc: BTreeMap::new(),
        }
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
        self.nodes[self.cursor].frozen_paths.extend(paths);
    }

    pub fn is_shared(&self, path: &str) -> bool {
        path_or_ancestor_in(&self.shared_namespaces, path)
    }

    pub fn mark_const(&mut self, path: impl Into<String>) {
        self.const_paths.insert(path.into());
    }

    pub fn is_const(&self, path: &str) -> bool {
        path_or_ancestor_in(&self.const_paths, path)
    }

    pub fn const_paths(&self) -> BTreeSet<String> {
        self.const_paths.clone()
    }

    pub fn mark_strict(&mut self, path: impl Into<String>) {
        self.strict_paths.insert(path.into());
    }

    pub fn is_strict(&self, path: &str) -> bool {
        self.strict_paths.contains(path)
    }

    pub fn strict_paths(&self) -> BTreeSet<String> {
        self.strict_paths.clone()
    }

    pub fn frozen_paths(&self) -> BTreeSet<String> {
        self.current_node().frozen_paths.clone()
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
        self.current_node().snapshot.clone()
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
        let frozen = self.current_node().frozen_paths.clone();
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
            let mut frozen = self.current_node().frozen_paths.clone();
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
        // If we undid earlier, discard redo branch beyond cursor
        if self.cursor + 1 < self.nodes.len() {
            self.nodes.truncate(self.cursor + 1);
        }

        let mut next_snapshot = self.current_node().snapshot.clone();
        for del in deletes {
            next_snapshot.remove(&del);
        }
        for (k, v) in changes {
            next_snapshot.insert(k, v);
        }

        let id = self.next_id;
        self.next_id += 1;
        let parent = Some(self.current_node().id);

        self.nodes.push(GraphNode {
            id,
            parent,
            label: label.into(),
            snapshot: next_snapshot,
            frozen_paths,
        });
        self.cursor = self.nodes.len() - 1;
        id
    }

    /// Step back one version in the Undo buffer.
    pub fn undo(&mut self) -> bool {
        if self.cursor > 0 {
            self.cursor -= 1;
            true
        } else {
            false
        }
    }

    /// Step forward one version in the Redo buffer.
    pub fn redo(&mut self) -> bool {
        if self.cursor + 1 < self.nodes.len() {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    /// Finalize the current snapshot as the new root and discard all Undo/Redo buffers.
    pub fn commit(&mut self) {
        let committed = GraphNode {
            id: self.current_node().id,
            parent: None,
            label: "committed".to_string(),
            snapshot: self.current_node().snapshot.clone(),
            frozen_paths: self.current_node().frozen_paths.clone(),
        };
        self.nodes = vec![committed];
        self.cursor = 0;
    }

    /// Return a cloned snapshot of all objects at the current cursor.
    pub fn snapshot(&self) -> BTreeMap<String, Value> {
        self.current_node().snapshot.clone()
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
            self.nodes.truncate(savepoint + 1);
            self.cursor = savepoint;
            true
        } else {
            false
        }
    }

    /// Remove temporary script-scoped variables after script execution completes.
    pub fn drop_prefix(&mut self, prefix: &str) {
        let prefix_dot = format!("{prefix}.");
        for node in &mut self.nodes {
            node.snapshot.retain(|k, _| !k.starts_with(&prefix_dot));
        }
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
                self.nodes[0].snapshot = changes;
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

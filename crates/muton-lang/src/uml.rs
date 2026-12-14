use std::collections::BTreeSet;
use std::fmt::Write;

use crate::ast::Visibility;
use crate::ir::{IrProgram, LockMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UmlFormat {
    Mermaid,
    PlantUml,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UmlKind {
    Object,
    Sequence,
    Dag,
}

pub fn generate_uml(ir: &IrProgram, kind: UmlKind, format: UmlFormat) -> String {
    match (kind, format) {
        (UmlKind::Object, UmlFormat::Mermaid) => render_object_mermaid(ir),
        (UmlKind::Object, UmlFormat::PlantUml) => render_object_plantuml(ir),
        (UmlKind::Sequence, UmlFormat::Mermaid) => render_sequence_mermaid(ir),
        (UmlKind::Sequence, UmlFormat::PlantUml) => render_sequence_plantuml(ir),
        (UmlKind::Dag, UmlFormat::Mermaid) => render_dag_mermaid(ir),
        (UmlKind::Dag, UmlFormat::PlantUml) => render_dag_plantuml(ir),
    }
}

fn sanitize_id(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn parent_boundary(path: &str) -> String {
    match path.rsplit_once('.') {
        Some((p, _)) if !p.is_empty() => p.to_string(),
        _ => path.to_string(),
    }
}

// ----------------------------------------------------------------------------
// 1. Object Diagram (+ import / boundary dependencies)
// ----------------------------------------------------------------------------

fn render_object_mermaid(ir: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "classDiagram").unwrap();

    let script_ns = format!("mutonse.{}.{}", ir.engine_id, ir.script_id);
    let script_id = sanitize_id(&script_ns);

    // Collect top-level script variables
    let script_vars: Vec<_> = ir
        .blocks
        .iter()
        .flat_map(|b| b.init_vars.iter())
        .filter(|v| parent_boundary(&v.path) == script_ns)
        .collect();

    writeln!(out, "    class {script_id}[\"{script_ns}\"] {{").unwrap();
    writeln!(out, "        <<script>>").unwrap();
    for v in &script_vars {
        let vis = match v.visibility {
            Visibility::Public => "+",
            Visibility::Protected => "#",
            Visibility::Private => "-",
        };
        writeln!(out, "        {vis}{} : {}", v.name, v.inferred_type).unwrap();
    }
    writeln!(out, "    }}").unwrap();

    // Modules
    for m in &ir.modules {
        let full = m.full_name();
        let mid = sanitize_id(&full);
        let kind_name = match m.kind {
            crate::ast::SpaceKind::Warding => "warding",
            crate::ast::SpaceKind::Unwarded => "unwarded",
        };
        let stereo = match m.visibility {
            Visibility::Public => format!("<<public {kind_name}>>"),
            Visibility::Protected => format!("<<protected {kind_name}>>"),
            Visibility::Private => format!("<<{kind_name}>>"),
        };
        writeln!(out, "    class {mid}[\"{full}\"] {{").unwrap();
        writeln!(out, "        {stereo}").unwrap();
        for v in &m.vars {
            let vis = match v.visibility {
                Visibility::Public => "+",
                Visibility::Protected => "#",
                Visibility::Private => "-",
            };
            writeln!(out, "        {vis}{} : {}", v.name, v.inferred_type).unwrap();
        }
        for func in &m.funcs {
            let vis = match func.visibility {
                Visibility::Public => "+",
                Visibility::Protected => "#",
                Visibility::Private => "-",
            };
            writeln!(out, "        {vis}:{}()", func.name).unwrap();
        }
        writeln!(out, "    }}").unwrap();
    }

    // Contracts
    for c in &ir.contracts {
        let cid = sanitize_id(&c.name);
        writeln!(out, "    class {cid}[\"{}\"] {{", c.name).unwrap();
        writeln!(out, "        <<contract>>").unwrap();
        for m in &c.members {
            match m {
                crate::ast::ContractMember::Var { name, type_hint, .. } => {
                    let ty = type_hint
                        .as_ref()
                        .map(|t| t.join("."))
                        .unwrap_or_else(|| "dynamic".to_string());
                    writeln!(out, "        +{name} : {ty}").unwrap();
                }
                crate::ast::ContractMember::Func { name, .. } => {
                    writeln!(out, "        +:{name}()").unwrap();
                }
            }
        }
        writeln!(out, "    }}").unwrap();
    }

    // Imported namespaces & dependencies
    let mut seen_imports = BTreeSet::new();
    for imp in &ir.imports {
        let name = imp.join(".");
        if seen_imports.insert(name.clone()) {
            let iid = sanitize_id(&name);
            writeln!(out, "    class {iid}[\"{name}\"] {{").unwrap();
            writeln!(out, "        <<imported>>").unwrap();
            writeln!(out, "    }}").unwrap();
            writeln!(out, "    {script_id} ..> {iid} : import").unwrap();
        }
    }

    // External boundary references from blocks
    let mut seen_refs = BTreeSet::new();
    for b in &ir.blocks {
        for p in b.inputs.iter().chain(b.outputs.iter()) {
            let boundary = parent_boundary(p);
            if boundary != script_ns && seen_refs.insert(boundary.clone()) && !seen_imports.contains(&boundary) {
                let bid = sanitize_id(&boundary);
                writeln!(out, "    {script_id} ..> {bid} : ref").unwrap();
            }
        }
    }

    out
}

fn render_object_plantuml(ir: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "@startuml").unwrap();
    writeln!(out, "title muton Object Diagram ({})", ir.script_id).unwrap();

    let script_ns = format!("mutonse.{}.{}", ir.engine_id, ir.script_id);
    let script_id = sanitize_id(&script_ns);

    let script_vars: Vec<_> = ir
        .blocks
        .iter()
        .flat_map(|b| b.init_vars.iter())
        .filter(|v| parent_boundary(&v.path) == script_ns)
        .collect();

    writeln!(out, "object \"{script_ns}\" as {script_id} <<script>> {{").unwrap();
    for v in &script_vars {
        writeln!(out, "    {} : {}", v.name, v.inferred_type).unwrap();
    }
    writeln!(out, "}}").unwrap();

    for m in &ir.modules {
        let full = m.full_name();
        let mid = sanitize_id(&full);
        let stereo = match m.visibility {
            Visibility::Public => "<<public>>",
            Visibility::Protected => "<<protected>>",
            Visibility::Private => "<<module>>",
        };
        writeln!(out, "object \"{full}\" as {mid} {stereo} {{").unwrap();
        for v in &m.vars {
            writeln!(out, "    {} : {}", v.name, v.inferred_type).unwrap();
        }
        writeln!(out, "}}").unwrap();
    }

    let mut seen_imports = BTreeSet::new();
    for imp in &ir.imports {
        let name = imp.join(".");
        if seen_imports.insert(name.clone()) {
            let iid = sanitize_id(&name);
            writeln!(out, "object \"{name}\" as {iid} <<imported>>").unwrap();
            writeln!(out, "{script_id} ..> {iid} : import").unwrap();
        }
    }

    writeln!(out, "@enduml").unwrap();
    out
}

// ----------------------------------------------------------------------------
// 2. Sequence Diagram (Blocks <-> Memory Boundaries)
// ----------------------------------------------------------------------------

fn render_sequence_mermaid(ir: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "sequenceDiagram").unwrap();
    writeln!(out, "    participant Scheduler as mutonse({})", ir.engine_id).unwrap();

    let mut boundaries = BTreeSet::new();
    for b in &ir.blocks {
        for p in b.inputs.iter().chain(b.outputs.iter()) {
            boundaries.insert(parent_boundary(p));
        }
        for l in &b.lock_targets {
            boundaries.insert(l.target_path.clone());
        }
    }
    for boundary in &boundaries {
        writeln!(out, "    participant {} as {boundary}", sanitize_id(boundary)).unwrap();
    }

    for b in &ir.blocks {
        let b_id = sanitize_id(&b.label);
        writeln!(out, "    participant {b_id} as {}", b.label).unwrap();

        if b.depends_on.is_empty() {
            writeln!(out, "    Scheduler->>{b_id}: dispatch").unwrap();
        } else {
            let deps: Vec<String> = b.depends_on.iter().map(|d| format!("block_{d}")).collect();
            writeln!(
                out,
                "    Scheduler->>{b_id}: await [{}] then dispatch",
                deps.join(", ")
            )
            .unwrap();
        }

        for l in &b.lock_targets {
            let lid = sanitize_id(&l.target_path);
            let mode = match l.mode {
                LockMode::Strict => "strict lock",
                LockMode::Write => "write lock",
            };
            let ward = if l.warding { "warding" } else { "unwarded" };
            writeln!(out, "    {b_id}->>{lid}: acquire {mode} ({ward})").unwrap();
        }

        for inp in &b.inputs {
            let bid = sanitize_id(&parent_boundary(inp));
            writeln!(out, "    {bid}-->>{b_id}: [in] {inp}").unwrap();
        }

        if b.is_loop {
            writeln!(out, "    Note over {b_id}: loop body ({} stmt)", b.body.len()).unwrap();
        } else {
            writeln!(out, "    Note over {b_id}: body ({} stmt)", b.body.len()).unwrap();
        }

        for out_path in &b.outputs {
            let bid = sanitize_id(&parent_boundary(out_path));
            writeln!(out, "    {b_id}->>{bid}: [out] attach {out_path}").unwrap();
        }
    }

    out
}

fn render_sequence_plantuml(ir: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "@startuml").unwrap();
    writeln!(out, "title muton Sequence Diagram ({})", ir.script_id).unwrap();
    writeln!(out, "participant \"mutonse({})\" as Scheduler", ir.engine_id).unwrap();

    let mut boundaries = BTreeSet::new();
    for b in &ir.blocks {
        for p in b.inputs.iter().chain(b.outputs.iter()) {
            boundaries.insert(parent_boundary(p));
        }
        for l in &b.lock_targets {
            boundaries.insert(l.target_path.clone());
        }
    }
    for boundary in &boundaries {
        writeln!(out, "participant \"{boundary}\" as {}", sanitize_id(boundary)).unwrap();
    }

    for b in &ir.blocks {
        let b_id = sanitize_id(&b.label);
        writeln!(out, "participant \"{}\" as {b_id}", b.label).unwrap();

        if b.depends_on.is_empty() {
            writeln!(out, "Scheduler -> {b_id} : dispatch").unwrap();
        } else {
            let deps: Vec<String> = b.depends_on.iter().map(|d| format!("block_{d}")).collect();
            writeln!(
                out,
                "Scheduler -> {b_id} : await [{}] then dispatch",
                deps.join(", ")
            )
            .unwrap();
        }

        for l in &b.lock_targets {
            let lid = sanitize_id(&l.target_path);
            let ward = if l.warding { "warding" } else { "unwarded" };
            writeln!(out, "{b_id} -> {lid} : lock ({}, {ward})", l.mode).unwrap();
        }

        for inp in &b.inputs {
            let bid = sanitize_id(&parent_boundary(inp));
            writeln!(out, "{bid} --> {b_id} : [in] {inp}").unwrap();
        }

        for out_path in &b.outputs {
            let bid = sanitize_id(&parent_boundary(out_path));
            writeln!(out, "{b_id} -> {bid} : [out] attach {out_path}").unwrap();
        }
    }

    writeln!(out, "@enduml").unwrap();
    out
}

// ----------------------------------------------------------------------------
// 3. Parallel Dependency DAG / Activity Diagram
// ----------------------------------------------------------------------------

fn render_dag_mermaid(ir: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "flowchart TD").unwrap();
    writeln!(out, "    Start((Start))").unwrap();
    writeln!(out, "    End((End))").unwrap();

    let mut has_dependents = BTreeSet::new();
    for b in &ir.blocks {
        for &d in &b.depends_on {
            has_dependents.insert(d);
        }
    }

    for b in &ir.blocks {
        let node = format!("B{}", b.id);
        let mut tags = Vec::new();
        if b.modifiers.strict {
            tags.push("strict");
        }
        match b.modifiers.warding {
            Some(crate::ast::SpaceKind::Warding) => tags.push("warding"),
            Some(crate::ast::SpaceKind::Unwarded) => tags.push("unwarded"),
            None => {}
        }
        if b.is_loop {
            tags.push("loop");
        }
        let tag_str = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join(", "))
        };
        writeln!(out, "    {node}[\"{}{tag_str}\"]", b.label).unwrap();

        if b.depends_on.is_empty() {
            writeln!(out, "    Start --> {node}").unwrap();
        } else {
            for &dep in &b.depends_on {
                writeln!(out, "    B{dep} -->|Promise| {node}").unwrap();
            }
        }

        if !has_dependents.contains(&b.id) {
            writeln!(out, "    {node} --> End").unwrap();
        }
    }

    if ir.blocks.is_empty() {
        writeln!(out, "    Start --> End").unwrap();
    }

    out
}

fn render_dag_plantuml(ir: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "@startuml").unwrap();
    writeln!(out, "title muton Parallel Dependency DAG ({})", ir.script_id).unwrap();

    let mut has_dependents = BTreeSet::new();
    for b in &ir.blocks {
        for &d in &b.depends_on {
            has_dependents.insert(d);
        }
    }

    for b in &ir.blocks {
        let node = format!("B{}", b.id);
        writeln!(out, "state \"{}\" as {node}", b.label).unwrap();
        if b.depends_on.is_empty() {
            writeln!(out, "[*] --> {node}").unwrap();
        } else {
            for &dep in &b.depends_on {
                writeln!(out, "B{dep} --> {node} : Promise").unwrap();
            }
        }
        if !has_dependents.contains(&b.id) {
            writeln!(out, "{node} --> [*]").unwrap();
        }
    }

    if ir.blocks.is_empty() {
        writeln!(out, "[*] --> [*]").unwrap();
    }

    writeln!(out, "@enduml").unwrap();
    out
}

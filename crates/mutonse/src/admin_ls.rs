//! `mutonse:ls` / `mutonse:count` 管理コマンドの引数解析と表示（REPL・gRPC 共通）。
//!
//! - `:ls [path] [-R | --depth N] [-l]`
//!   - `path` を指定すると、そのパス自身と配下（`path.*`）だけを表示する（スクリプト側の `path:ls` と同じ範囲）。
//!   - 既定は 1 階層だけを表示し、さらに子を持つバウンダリーは `path/ (直下の子の数)` に畳む。
//!   - `-R` は全階層を展開し、`--depth N` は N 階層まで展開する。
//!   - 値は既定で 1 行に収まるよう切り詰める。`-l` で全体を表示する。
//! - `:count [path]`: `path` 自身と配下の値の数（スクリプト側の `path:count` と同じ数え方）。

use std::collections::{BTreeMap, BTreeSet};

use muton_lang::ast::Visibility;

use crate::value::Value;

/// 既定表示で値として出す最大文字数（超えた分は `...` と残り文字数で示す）。
pub(crate) const VALUE_PREVIEW_CHARS: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LsOptions {
    /// 絞り込むパス（空ならエンジン全体）。
    pub path: String,
    /// 展開する階層数。`None` は全階層（`-R`）。
    pub depth: Option<usize>,
    /// 値を切り詰めずに表示する（`-l`）。
    pub long: bool,
}

impl Default for LsOptions {
    fn default() -> Self {
        Self {
            path: String::new(),
            depth: Some(1),
            long: false,
        }
    }
}

const LS_USAGE: &str = "usage: :ls [path] [-R | --depth N] [-l]";
const COUNT_USAGE: &str = "usage: :count [path]";

fn normalize_path(raw: &str) -> String {
    raw.trim_end_matches('.').to_string()
}

pub(crate) fn parse_ls_args(args: &[&str]) -> Result<LsOptions, String> {
    let mut opts = LsOptions::default();
    let mut path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if let Some(v) = a.strip_prefix("--depth=") {
            opts.depth = Some(parse_depth(v)?);
        } else if a == "--depth" {
            let Some(v) = args.get(i + 1) else {
                return Err(format!("--depth requires a number\n{LS_USAGE}"));
            };
            opts.depth = Some(parse_depth(v)?);
            i += 1;
        } else if a == "--long" {
            opts.long = true;
        } else if a == "--recursive" {
            opts.depth = None;
        } else if let Some(flags) = a
            .strip_prefix('-')
            .filter(|f| !f.is_empty() && !f.starts_with('-'))
        {
            for c in flags.chars() {
                match c {
                    'R' => opts.depth = None,
                    'l' => opts.long = true,
                    _ => return Err(format!("unknown option '-{c}'\n{LS_USAGE}")),
                }
            }
        } else if a.starts_with('-') {
            return Err(format!("unknown option '{a}'\n{LS_USAGE}"));
        } else if path.is_some() {
            return Err(format!("too many paths: '{a}'\n{LS_USAGE}"));
        } else {
            path = Some(normalize_path(a));
        }
        i += 1;
    }
    opts.path = path.unwrap_or_default();
    Ok(opts)
}

fn parse_depth(v: &str) -> Result<usize, String> {
    match v.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(format!(
            "--depth must be an integer >= 1 (got '{v}')\n{LS_USAGE}"
        )),
    }
}

pub(crate) fn parse_count_args(args: &[&str]) -> Result<String, String> {
    match args {
        [] => Ok(String::new()),
        [p] if !p.starts_with('-') => Ok(normalize_path(p)),
        _ => Err(COUNT_USAGE.to_string()),
    }
}

/// `base` 自身と配下（`base.*`）のキーを返す。`base` が空なら全キー。
fn keys_under<'a>(
    snap: &'a BTreeMap<String, Value>,
    base: &'a str,
) -> impl Iterator<Item = (&'a String, &'a Value)> + 'a {
    let base_dot = format!("{base}.");
    snap.iter()
        .filter(move |(k, _)| base.is_empty() || k.as_str() == base || k.starts_with(&base_dot))
}

pub(crate) fn count_under(snap: &BTreeMap<String, Value>, base: &str) -> usize {
    keys_under(snap, base).count()
}

fn visibility_tag(v: Visibility) -> &'static str {
    match v {
        Visibility::Public => "[public] ",
        Visibility::Protected => "[protected] ",
        Visibility::Private => "",
    }
}

/// 値を 1 行の短い表示にする（改行・タブはエスケープし、長ければ切り詰める）。
pub(crate) fn preview_value(val: &Value, long: bool) -> String {
    let full = val.to_string();
    if long {
        return full;
    }
    let escaped: String = full
        .chars()
        .flat_map(|c| match c {
            '\n' => vec!['\\', 'n'],
            '\r' => vec!['\\', 'r'],
            '\t' => vec!['\\', 't'],
            c => vec![c],
        })
        .collect();
    let total = escaped.chars().count();
    if total <= VALUE_PREVIEW_CHARS {
        escaped
    } else {
        let head: String = escaped.chars().take(VALUE_PREVIEW_CHARS).collect();
        format!("{head}... (+{} chars)", total - VALUE_PREVIEW_CHARS)
    }
}

pub(crate) fn render_ls(
    snap: &BTreeMap<String, Value>,
    opts: &LsOptions,
    visibility: impl Fn(&str) -> Visibility,
) -> String {
    let base = opts.path.as_str();
    // 表示行（パス順に並べる）。値の行と畳んだバウンダリーの行を同じ並びに混ぜる。
    let mut leaves: Vec<(&str, &Value)> = Vec::new();
    // 畳んだバウンダリー → 直下の子の名前
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (key, val) in keys_under(snap, base) {
        let rel = if base.is_empty() {
            key.as_str()
        } else if key == base {
            leaves.push((key.as_str(), val));
            continue;
        } else {
            &key[base.len() + 1..]
        };
        let segs: Vec<&str> = rel.split('.').collect();
        match opts.depth {
            Some(d) if segs.len() > d => {
                let mut prefix = base.to_string();
                for s in &segs[..d] {
                    if !prefix.is_empty() {
                        prefix.push('.');
                    }
                    prefix.push_str(s);
                }
                groups
                    .entry(prefix)
                    .or_default()
                    .insert(segs[d].to_string());
            }
            _ => leaves.push((key.as_str(), val)),
        }
    }

    if leaves.is_empty() && groups.is_empty() {
        return if base.is_empty() {
            "(no objects)\n".to_string()
        } else {
            format!("(no objects under {base})\n")
        };
    }

    let mut lines: Vec<(String, String)> = Vec::with_capacity(leaves.len() + groups.len());
    for (path, val) in leaves {
        lines.push((
            path.to_string(),
            format!(
                "  {}{} = {}\n",
                visibility_tag(visibility(path)),
                crate::key_path::display_path(path),
                preview_value(val, opts.long)
            ),
        ));
    }
    for (prefix, children) in groups {
        let line = format!(
            "  {}{}/ ({})\n",
            visibility_tag(visibility(&prefix)),
            crate::key_path::display_path(&prefix),
            children.len()
        );
        lines.push((prefix, line));
    }
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    lines.into_iter().map(|(_, l)| l).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(entries: &[(&str, Value)]) -> BTreeMap<String, Value> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn sample() -> BTreeMap<String, Value> {
        snap(&[
            ("x", Value::Int(1)),
            ("bank.alice", Value::Int(10)),
            ("bank.bob", Value::Int(20)),
            ("bank.vault.gold", Value::Int(5)),
            ("bank.vault.silver", Value::Int(7)),
            ("bank.vault.deep.k", Value::Int(9)),
            ("bankrupt", Value::Bool(false)),
        ])
    }

    fn vis(p: &str) -> Visibility {
        if p == "bank" || p.starts_with("bank.") {
            Visibility::Public
        } else {
            Visibility::Private
        }
    }

    #[test]
    fn default_shows_one_level_with_child_counts() {
        let out = render_ls(&sample(), &LsOptions::default(), vis);
        assert_eq!(out, "  [public] bank/ (3)\n  bankrupt = false\n  x = 1\n");
    }

    #[test]
    fn path_filters_to_boundary_and_matches_script_ls_scope() {
        let opts = parse_ls_args(&["bank"]).unwrap();
        let out = render_ls(&sample(), &opts, vis);
        assert_eq!(
            out,
            "  [public] bank.alice = 10\n  [public] bank.bob = 20\n  [public] bank.vault/ (3)\n"
        );
        // `bankrupt` は `bank` の配下ではない（スクリプト側 `bank:ls` と同じ範囲）
        assert!(!out.contains("bankrupt"));
        assert_eq!(count_under(&sample(), "bank"), 5);
        assert_eq!(count_under(&sample(), ""), 7);
        assert_eq!(count_under(&sample(), "nope"), 0);
    }

    #[test]
    fn recursive_and_depth() {
        let opts = parse_ls_args(&["-R", "bank"]).unwrap();
        let out = render_ls(&sample(), &opts, vis);
        assert_eq!(out.lines().count(), 5);
        assert!(out.contains("bank.vault.deep.k = 9"));

        let opts = parse_ls_args(&["bank", "--depth", "2"]).unwrap();
        let out = render_ls(&sample(), &opts, vis);
        assert!(out.contains("bank.vault.gold = 5"));
        assert!(out.contains("[public] bank.vault.deep/ (1)"));
        assert!(!out.contains("deep.k"));

        assert_eq!(parse_ls_args(&["--depth=3"]).unwrap().depth, Some(3));
        assert!(parse_ls_args(&["--depth", "0"]).is_err());
        assert!(parse_ls_args(&["--depth"]).is_err());
    }

    #[test]
    fn leaf_path_and_missing_path() {
        let opts = parse_ls_args(&["bank.alice"]).unwrap();
        assert_eq!(
            render_ls(&sample(), &opts, vis),
            "  [public] bank.alice = 10\n"
        );
        let opts = parse_ls_args(&["nope"]).unwrap();
        assert_eq!(
            render_ls(&sample(), &opts, vis),
            "(no objects under nope)\n"
        );
        assert_eq!(
            render_ls(&BTreeMap::new(), &LsOptions::default(), vis),
            "(no objects)\n"
        );
    }

    #[test]
    fn long_values_are_truncated_unless_l() {
        let long = "a".repeat(100);
        let s = snap(&[("t", Value::str(format!("line1\n{long}")))]);
        let out = render_ls(&s, &LsOptions::default(), vis);
        assert!(out.starts_with("  t = line1\\naaaa"), "{out}");
        assert!(out.contains("... (+47 chars)"), "{out}");

        let opts = parse_ls_args(&["-l"]).unwrap();
        let out = render_ls(&s, &opts, vis);
        assert!(out.contains(&long));
        assert!(out.contains("line1\n"));

        let opts = parse_ls_args(&["-lR"]).unwrap();
        assert!(opts.long && opts.depth.is_none());
    }

    #[test]
    fn rejects_bad_args() {
        assert!(parse_ls_args(&["-x"]).is_err());
        assert!(parse_ls_args(&["--limit", "3"]).is_err());
        assert!(parse_ls_args(&["a", "b"]).is_err());
        assert!(parse_count_args(&["a", "b"]).is_err());
        assert!(parse_count_args(&["-R"]).is_err());
        assert_eq!(parse_count_args(&["bank."]).unwrap(), "bank");
    }
}

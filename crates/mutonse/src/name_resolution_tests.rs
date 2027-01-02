//! 名前の配置と解決順（docs/muton-script.md 3 章「名前の配置と解決順」）を保証するテスト。
//!
//! 1 つのエンジンに複数のスクリプトを続けて読み込む必要があるため、`tests/run.sh`
//! （1 ファイル単位）ではなく Rust のテストで検証する。
//! 現行実装が仕様に追いついていないテストは `#[ignore = "KNOWN_ISSUES #NN ..."]` を付けている。
//! 全件を確認するときは `cargo test -p mutonse name_resolution -- --include-ignored` を使う。
//! 対応する障害が直ったら、そのテストの `#[ignore]` を外すこと。

use super::*;

const BANK: &str = "var bonus = 1;\n\
bank { var balance = 0; func deposit(n) { balance += n + bonus; } }\n";

fn engine() -> Engine {
    Engine::new("local")
}

fn int(e: &Engine, path: &str) -> Option<i64> {
    match e.read(path) {
        Some(Value::Int(v)) => Some(v),
        _ => None,
    }
}

fn keys(e: &Engine) -> Vec<String> {
    e.snapshot().keys().cloned().collect()
}

// ---- 配置 ----

/// ファイル内で宣言したバウンダリーは、ファイルバウンダリーの下に置かれる（ルートには置かない）。
#[test]
fn name_resolution_boundary_is_placed_under_file_boundary() {
    let e = engine();
    e.run_source(BANK).unwrap();
    assert_eq!(
        int(&e, "mutonse.local.script_1.bank.balance"),
        Some(0),
        "keys: {:?}",
        keys(&e)
    );
    assert_eq!(e.read("bank.balance"), None, "keys: {:?}", keys(&e));
}

/// `//! muton:boundary` を指定したファイルのバウンダリーは、その名前の下に置かれる。
#[test]
fn name_resolution_boundary_is_placed_under_named_file_boundary() {
    let e = engine();
    e.run_source("//! muton:boundary my.app\nvar bonus = 1;\nbank { var balance = 0; }\n")
        .unwrap();
    assert_eq!(int(&e, "mutonse.local.my.app.bonus"), Some(1));
    assert_eq!(
        int(&e, "mutonse.local.my.app.bank.balance"),
        Some(0),
        "keys: {:?}",
        keys(&e)
    );
}

/// メモリ空間を形成する変数は、スクリプトの終了後も維持される。
#[test]
fn name_resolution_top_level_vars_persist_after_script_end() {
    let e = engine();
    e.run_source("var bonus = 1;\n").unwrap();
    e.run_source("var other = 2;\n").unwrap();
    assert_eq!(int(&e, "mutonse.local.script_1.bonus"), Some(1));
}

// ---- 解決順 ----

/// 1. 現在のバウンダリー: バウンダリー内 func では自身のメンバー（const を含む）がスクリプト変数より優先される。
#[test]
fn name_resolution_own_member_wins_over_file_var() {
    let e = engine();
    let out = e
        .run_source(
            "var k = 100;\no { const k = 1; func get() { return k; } }\n{ stdout << o:get(); }\n",
        )
        .unwrap();
    assert_eq!(out.stdout, "1");
}

/// 1. 現在のバウンダリー: func の仮引数はバウンダリーのメンバーより優先される。
#[test]
fn name_resolution_param_wins_over_member() {
    let e = engine();
    let out = e
        .run_source("o { var n = 1; func f(n) { return n * 10; } }\n{ stdout << o:f(3); }\n")
        .unwrap();
    assert_eq!(out.stdout, "30");
}

/// 2. ファイルバウンダリー: 自分のファイルの変数は、兄弟ファイルの同名変数より優先される。
#[test]
fn name_resolution_file_var_wins_over_sibling() {
    let e = engine();
    e.run_source("var x = 1;\n").unwrap();
    let out = e.run_source("var x = 2;\nstdout << x;\n").unwrap();
    assert_eq!(out.stdout, "2");
}

/// 3. ローカルバウンダリー: 異なる名前空間の兄弟ファイルバウンダリーは短い名前で見えず、
/// 未定義エラーの hint に完全修飾名のサジェスチョンが出る（選択肢 2）。
#[test]
fn name_resolution_sibling_boundary_found_at_local_step() {
    let e = engine();
    e.run_source(BANK).unwrap();
    let res = e.run_source("var bonus = 1000;\nbank:deposit(1);\nstdout << bank.balance;\n");
    assert!(
        res.is_err(),
        "sibling private boundary must not be implicitly resolved by short name"
    );
    let err_msg = match res.unwrap_err() {
        EngineError::Runtime(r) => format!("{} (hint: {})", r.message, r.hint),
        other => other.to_string(),
    };
    assert!(
        err_msg.contains("mutonse.local.script_1.bank"),
        "expected suggestion hint pointing to mutonse.local.script_1.bank, got: {err_msg}"
    );
}

/// 3. ローカルバウンダリー: REPL で宣言した変数はスクリプトから短い名前で見える。
#[test]
fn name_resolution_repl_var_visible_at_local_step() {
    let e = engine();
    e.run_interactive("var limit = 7;").unwrap();
    let out = e.run_source("stdout << limit;\n").unwrap();
    assert_eq!(out.stdout, "7");
}

/// 探索はローカル名前空間に閉じる: 他ノードからマウントしたリモートコピーは短い名前で暗黙に探さない。
#[test]
fn name_resolution_does_not_search_remote_mounts() {
    let e = engine();
    let mut mounted = BTreeMap::new();
    mounted.insert("mutonse.peer1.rate".to_string(), Value::Int(9));
    e.mount_peer_objects("peer1", "http://127.0.0.1:1", mounted);
    let res = e.run_source("stdout << rate;\n");
    assert!(
        res.is_err(),
        "remote mount must not be resolved by short name: {:?}",
        res.map(|o| o.stdout)
    );
}

// ---- func の自由変数（静的スコープ） ----

/// 外部からのメッセージでも、自由変数は func を定義したファイルで解決される。
#[test]
fn name_resolution_free_var_static_on_remote_call() {
    let e = engine();
    e.run_source(BANK).unwrap();
    e.run_source("var bonus = 1000;\n").unwrap();
    let target = "mutonse.local.script_1.bank";
    e.handle_remote_call(crate::mesh::RemoteCaller::Admin, target, "deposit", &[Value::Int(1)])
        .unwrap();
    assert_eq!(
        int(&e, "mutonse.local.script_1.bank.balance"),
        Some(2),
        "keys: {:?}",
        keys(&e)
    );
}

/// 自由変数を持たないスクリプトから完全修飾名で呼んでも、定義したファイルの変数で解決される（エラーにならない）。
#[test]
fn name_resolution_free_var_static_from_script_without_it() {
    let e = engine();
    e.run_source(BANK).unwrap();
    let out = e
        .run_source(
            "mutonse.local.script_1.bank:deposit(1);\nstdout << mutonse.local.script_1.bank.balance;\n",
        )
        .unwrap();
    assert_eq!(out.stdout, "2");
}

/// 呼び出し元ブロックの局所変数は func 本体から見えない。
#[test]
fn name_resolution_caller_locals_not_visible_in_func() {
    let e = engine();
    let res = e.run_source(
        "func read_secret() { return secret; }\n{ var secret = 42; stdout << read_secret(); }\n",
    );
    assert!(res.is_err());
}

// ---- 同名定義と曖昧な参照 ----

/// 匿名ファイル同士が同じ名前のバウンダリーを定義すること自体はエラーにならない。
#[test]
fn name_resolution_same_boundary_name_in_two_files_is_allowed() {
    let e = engine();
    e.run_source(BANK).unwrap();
    e.run_source("bank { var balance = 5; }\n").unwrap();
}

/// 自分のファイルにあるバウンダリーは、兄弟に同名があっても曖昧にならない（2. で決まる）。
#[test]
fn name_resolution_own_file_boundary_not_ambiguous() {
    let e = engine();
    e.run_source(BANK).unwrap();
    let out = e
        .run_source("bank { var balance = 5; }\nstdout << bank.balance;\n")
        .unwrap();
    assert_eq!(out.stdout, "5");
    assert_eq!(int(&e, "mutonse.local.script_1.bank.balance"), Some(0));
}

/// 別名前空間に複数候補がある場合、短い名前での参照はエラーになり両候補を hint で提案する。
#[test]
fn name_resolution_ambiguous_reference_fails_before_execution() {
    let e = engine();
    e.run_source(BANK).unwrap();
    e.run_source("bank { var balance = 5; func deposit(n) { balance += n; } }\n")
        .unwrap();
    let res = e.run_source("var marker = 1;\nbank:deposit(1);\n");
    assert!(res.is_err(), "ambiguous short name must fail");
    let err_msg = match res.unwrap_err() {
        EngineError::Runtime(r) => format!("{} (hint: {})", r.message, r.hint),
        other => other.to_string(),
    };
    assert!(
        err_msg.contains("mutonse.local.script_1.bank")
            && err_msg.contains("mutonse.local.script_2.bank"),
        "expected both candidates in hint, got: {err_msg}"
    );
}

/// 曖昧な場合でも、完全修飾名なら解決できる。
#[test]
fn name_resolution_fully_qualified_name_resolves_ambiguity() {
    let e = engine();
    e.run_source(BANK).unwrap();
    e.run_source("bank { var balance = 5; func deposit(n) { balance += n; } }\n")
        .unwrap();
    e.run_source("mutonse.local.script_1.bank:deposit(1);\n")
        .unwrap();
    assert_eq!(int(&e, "mutonse.local.script_1.bank.balance"), Some(2));
    assert_eq!(int(&e, "mutonse.local.script_2.bank.balance"), Some(5));
}

// ---- 共通メモリ空間（//! muton:boundary の共有） ----

/// 同じ `//! muton:boundary` を指定したファイルは 1 つのメモリ空間を共有し、新しい名前は追加できる。
#[test]
fn name_resolution_shared_boundary_adds_new_names() {
    let e = engine();
    e.run_source("//! muton:boundary my.app\nvar bonus = 1;\n")
        .unwrap();
    e.run_source("//! muton:boundary my.app\nvar rate = 5;\n")
        .unwrap();
    assert_eq!(int(&e, "mutonse.local.my.app.bonus"), Some(1));
    assert_eq!(int(&e, "mutonse.local.my.app.rate"), Some(5));
}

/// 共通メモリ空間で名前が衝突したら、後から読み込んだスクリプトが読み込み時にエラーになり、実行されない。
#[test]
fn name_resolution_shared_boundary_collision_fails_at_load() {
    let e = engine();
    e.run_source("//! muton:boundary my.app\nvar bonus = 1;\n")
        .unwrap();
    let res = e.run_source("//! muton:boundary my.app\nvar rate = 5;\nvar bonus = 1000;\n");
    assert!(res.is_err(), "collision must fail at load");
    assert_eq!(
        int(&e, "mutonse.local.my.app.bonus"),
        Some(1),
        "value must not be overwritten"
    );
    assert_eq!(
        e.read("mutonse.local.my.app.rate"),
        None,
        "the colliding script must not run"
    );
}

/// 共通メモリ空間でのバウンダリー名の衝突も読み込み時にエラーになる。
#[test]
fn name_resolution_shared_boundary_boundary_collision_fails_at_load() {
    let e = engine();
    e.run_source("//! muton:boundary my.app\nbank { var balance = 0; }\n")
        .unwrap();
    let res = e.run_source("//! muton:boundary my.app\nbank { var balance = 9; }\n");
    assert!(res.is_err(), "boundary collision must fail at load");
}

/// 同じファイルの再読み込みは衝突として扱わない。
#[test]
fn name_resolution_reloading_same_file_is_not_collision() {
    let dir = std::env::temp_dir().join(format!("muton_nr_{}", Engine::generate_id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("util.mtn");
    fs::write(&path, "//! muton:boundary my.util\nvar version = 1;\n").unwrap();
    let e = engine();
    e.run_file(&path).unwrap();
    let res = e.run_file(&path);
    let _ = fs::remove_dir_all(&dir);
    assert!(
        res.is_ok(),
        "reloading the same file must not collide: {:?}",
        res.err()
    );
    assert_eq!(int(&e, "mutonse.local.my.util.version"), Some(1));
}

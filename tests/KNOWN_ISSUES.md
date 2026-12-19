# 既知障害と再現スクリプトの対応表

障害対応の作業リストです。各障害に、再現できるスクリプトを対応付けています。

- 確認対象: master `63eabe4`（2026-12-17、#29 ファイル指定 :serialize / :restore の muton.fs 依存追跡を含む）。過去の確認: `b285de9`（v0.1.3 と同じコード）、`b1d66e5`、`4cfa6b1`、`d6e2644`。
- 確認環境: Linux x86_64、4 コア、`cargo build --release -p muton-cli`
- 「再現」欄の回数は、同じスクリプトを続けて実行したときの結果の内訳です。非決定的な障害は `tests/run.sh -n 20` で確認してください。
- ★ は今回新しく追加した再現スクリプトです。
- 直したら、該当スクリプトの `// 状態:` を更新し、この表の「再現」欄を「解消（コミット）」に書き換えてください。
- あわせて [expected-failures.txt](expected-failures.txt)（CI が照合する既知 FAIL の一覧）から該当行を消してください。消し忘れると CI が「既知 FAIL が PASS になった」として失敗します。新しい障害を登録するときは逆に行を足します。

全体: `tests/` 122 件中 96 PASS / 26 FAIL（develop `834ba28` ＋ ADR-015 改訂。`import_path_ok` を `import_path_rejected` に変えて PASS、取り込み構文の試験 5 件を追加し受理の 3 件が #27 で FAIL）。その前は 114 件中 92 PASS / 22 FAIL（develop `babe603` ＋ ADR-019。#8 を仕様どおりに変更し、`rollback_external_fs` の期待値を「ファイルが残る」に変えて PASS）。`47421a2` 時点は 114 件中 91 PASS / 23 FAIL（#26 の 4 件を追加。旧 `strict_block` は `strict_var` に置き換え）。`63eabe4` 時点は 111 件中 92 PASS / 19 FAIL（`b285de9` 77 / 34、`b1d66e5` 83 / 28、`4cfa6b1` 90 / 21、`d6e2644` 91 / 20）。26 件はすべて下表の未解消の障害に対応。

`b1d66e5` で解消: #1、#2、#5、#6、#21（コード側。`docs/mutonse.md` 4.1 の記述は PR #31（`56dcf69`）で修正し、#21 は完全に解消）。下表の解消行は 100 回実行して全回一致を確認した結果です。

`4cfa6b1` で解消: #3。再現スクリプト 8 本を各 50 回実行して全回一致。

`d6e2644` で解消: #4。再現スクリプトを 50 回実行して全回一致。ただし `performance/fib25` が 0.30 秒 → 0.40 秒（約 1.3 倍）に遅くなった（`.limit` 1.0 秒以内なので PASS）。

`63eabe4` で解消: #7。再現スクリプトを 50 回実行して全回一致（古いファイルが残っている状態でも 20 回中 20 回一致）。

## A. データ消失・非決定（並列の正しさ）

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 1 | func 経由の副作用がロック外で更新され、加算が消える | `tests/concept/seq_equiv_func_effect.mtn`<br>`examples/llm/pending/func_effect_in_blocks.mtn` | 20<br>5 | 100 回中 100 回 20<br>100 回中 100 回 5 | 解消（b1d66e5） |
| 2 | WAR（読んでから書く）の順序が非決定 | `tests/concept/seq_equiv_war.mtn`<br>`examples/llm/pending/read_then_write_order.mtn` | 10 | 100 回中 100 回 10（両方） | 解消（b1d66e5） |
| 3 | ブロック内 for/foreach・入れ子 var が外側変数を収集しない。単純名は `undefined variable`、修飾パスは書き込みが黙って消える | 単純名: `tests/functional/concurrency/block_for_outer_var.mtn`、`block_foreach_outer_var.mtn`、`nested_var_init_reads_outer.mtn`、`tests/concept/seq_equiv_mixed_blocks.mtn`、`examples/llm/pending/loop_in_block.mtn`<br>修飾パス: `tests/functional/concurrency/independent_boundary_loops.mtn`、`same_boundary_loops.mtn`、`tests/load/many_boundaries_200.mtn` | 外側変数に反映 | 8 本とも 50 回中 50 回正しい値 | 解消（4cfa6b1） |
| 4 | func 本体の自由変数が [in] に入らない | `tests/functional/concurrency/func_free_var.mtn` | 外側変数を読める | 50 回中 50 回 `6` | 解消（d6e2644） |
| 5 | for/while 内の `:push` が消える | `tests/concept/seq_equiv_message_mutation.mtn`（1000 回）<br>`tests/functional/basic/array_push_in_loop.mtn`（2 万回）<br>`examples/llm/pending/push_in_for_loop.mtn`（4 回） | 1000 / 20000 / 4 | 100 回中 100 回正しい値（3 本とも） | 解消（b1d66e5） |
| 6 | `freeze` 後も書き込みが通る | `tests/concept/freeze_blocks_write.mtn`<br>`examples/llm/pending/freeze.mtn` | `rejected` / `1 true` | 100 回中 100 回正しい結果（両方） | 解消（b1d66e5） |
| 7 | serialize→restore の順序が不定（restore が書き出しより先に走る） | `tests/redundancy/serialize_file_roundtrip.mtn` | `5a` | 50 回中 50 回 `5a` | 解消（63eabe4） |

## B. トランザクション / エラー処理

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 8 | （仕様どおりと判断。下の「優先度と対応版」を参照）try のロールバック後も try 内で `fs:write` したファイルが残る | `tests/concept/rollback_external_fs.mtn` | ファイルが残る（ADR-019。旧期待は `false`） | 毎回残る | 仕様どおり（障害ではない） |
| 9 | `err.code` が `runtime.error` に潰れる | `tests/functional/error_handling/err_codes_distinguish_kinds.mtn`<br>`examples/llm/pending/err_code_kinds.mtn` | 種類ごとに別コード | `math.division_by_zero` / `type.mismatch` 等に分離（`true`） | 解消（`executor.rs` / `native.rs`） |
| 10 | （仕様どおりと判断。2026-12-19 明確化）`bail` の `user_code` は終了コードにならない | ★`tests/functional/error_handling/bail_exit_code.mtn`<br>`tests/redundancy/stdout_before_bail.mtn` | 終了コード 1（ADR-010 明確化。任意の終了コードでのスクリプト離脱は派生 Issue #38 `:exit(code)`） | 毎回 1 | 仕様どおり（障害ではない） |
| 11 | 実行時エラーに行番号が出ない | ★`tests/functional/error_handling/runtime_error_line_number.mtn`<br>`tests/concept/failfast_undefined_function_message.mtn`（#22 と複合） | stderr に `5:` / `2:` | `RuntimeError: division by zero` のみ | する（ParseError には行・列が出る） |

## C. 実行環境・安定性

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 12 | 深い再帰で stack overflow、プロセスが abort | `tests/functional/basic/recursion_depth_1000.mtn`<br>`tests/redundancy/recursion_overflow_catchable.mtn`<br>`tests/load/deep_recursion_10000.mtn` | 完走 / recover で捕捉 | `1000` / `recovered` / `10000`（明示的ヒープコールスタック + `MAX_CALL_DEPTH = 16384`） | 解消（`executor.rs` 案 C） |
| 13 | stdout がブロック終了まで出ず、bail 前の出力が消える | `tests/redundancy/stdout_before_bail.mtn`<br>`examples/llm/pending/stdout_before_bail.mtn` | `a` が出る | 毎回 `a` を即時出力 | 解消（a9a5f24） |
| 14 | 整数オーバーフローが黙ってラップ | `tests/functional/basic/int_overflow_fail_fast.mtn` | `overflow` | 毎回 `-9223372036854775808` | する |
| 15 | ループ上限が固定値（100 万、ブロック内 10 万） | `tests/functional/basic/loop_no_fixed_limit.mtn`<br>`tests/load/long_loop_10m.mtn`<br>`tests/functional/basic/nested_loop_no_fixed_limit.mtn` | 完走 | 毎回 `exceeded maximum iteration limit (1000000)`<br>同上<br>毎回 `nested for loop exceeded iteration limit` | する（#3 解消で 3 本目も #15 を直接検出するようになった） |

## D. 言語機能の未実装

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 16 | バウンダリーを値として関数の引数に渡せない（ADR-012） | ★`tests/functional/basic/boundary_as_func_arg.mtn`<br>`examples/llm/pending/option_boundary_argument.mtn`（契約付き） | 9000 | 毎回 `undefined variable 'opt'` | する |
| 17 | `obj.xs:push(v)` でバウンダリー内の配列に追加できない | ★`tests/functional/basic/boundary_array_push.mtn` | 2 | 毎回 `':push' target 'o.xs' is not an array` | する |
| 18 | `import ... as`、`use ... as` が構文エラー（`import "path"` は ADR-015 改訂で廃止。#27 を参照）。バウンダリー宣言の中の `import` が受理される（ADR-003 改訂でファイル直下だけ） | ★`tests/syntax/import_alias_ok.mtn`<br>★`tests/syntax/use_alias_ok.mtn`<br>`tests/syntax/use_in_block_ok.mtn`<br>`tests/syntax/import_in_boundary_rejected.mtn`<br>`examples/llm/pending/import_alias.mtn`<br>（`tests/syntax/import_in_block_rejected.mtn` は現状でも PASS） | parse 成功 / 拒否 | `expected ';', found 'as'`<br>`expected ';', found 'muton'`<br>同上<br>受理される | する |
| 27 | スクリプトの取り込み構文 `warding` / `unwarded <name> "<path>";`（ADR-015 5 章、2026-12-19）が未実装 | `tests/syntax/include_warding_ok.mtn`、`tests/syntax/include_unwarded_ok.mtn`、`tests/syntax/include_in_block_ok.mtn`（受理）<br>`tests/syntax/import_path_rejected.mtn`、`include_requires_granularity.mtn`、`include_no_contract.mtn`（拒否。現状でも PASS） | 受理 / 拒否 | `block modifier must be followed by a block or control statement, found 'util'` | する（受理の 3 件が FAIL） |

補足: 「foreach の対象にバウンダリーを渡すと `undefined variable`」は、仕様上 foreach は配列と `stdin:lines` だけが対象（`docs/llm/good-vs-bad.md` 4.2）なので障害ではありません。#16 は関数引数に絞っています。

## E. 性能・構造（障害の手前）

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 19 | （仕様どおりと判断。下の「優先度と対応版」を参照）トップレベル変数が一つの境界に乗り、別々の変数を書くブロックでも逐次になる | ★`tests/performance/toplevel_vars_parallel.mtn`（比較基準 ★`boundary_vars_parallel.mtn`） | 基準と同程度の時間 | 0.145 秒。基準（別バウンダリー）は 0.077 秒、1 ブロックだけなら 0.074 秒で、ちょうど 2 倍 | する（出力は正しいので時間を比べて判定） |
| 20 | 2,000 ブロックで遅い（全量クローン、1 ブロック 1 OS スレッド、単一 Mutex） | `tests/load/many_blocks_2000.mtn` | 5 秒以内 | 30.2 秒 | する |
| 21 | 「warding された変数に触れるブロックは逐次実行」の規則が未実装。`docs/mutonse.md` 4.1 は逆の記述（Read はロックしない） | `tests/concept/seq_equiv_raw.mtn`（書き→読み）<br>#1、#2 のスクリプトも同じ規則の違反 | `23` | 100 回中 100 回 `23` | 解消（コードは b1d66e5、`docs/mutonse.md` 4.1 は PR #31 の `56dcf69` で修正） |

## 一覧に無かった障害

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 22 | 未定義関数のエラーに AST の Debug 表現が出る | `tests/concept/failfast_undefined_function_message.mtn` | `nosuch` と行番号を含み `Expr {` を含まない | `undefined function 'Expr { kind: Ident("nosuch"), span: ...` | する |

## 仕様適合チェックで見つかった障害（2026-12-17、`63eabe4`）

`tests/run.sh` は 1 ファイル単位のため、複数スクリプトを同じエンジンで続けて実行する再現は Rust（`Engine::run_source` を 2 回呼ぶ）で行った。

| # | 障害 | 再現手順 | 期待（ADR-015「1 ファイル＝1 バウンダリー」、仕様 5.4 内→外解決） | `63eabe4` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 23 | ファイル内で宣言したバウンダリーがファイルバウンダリーの下ではなくルートに置かれる | script_1: `var bonus = 1;` `bank { var balance = 0; func deposit(n) { balance += n + bonus; } }` | `script_1.bank.balance` | `bank.balance`（ルート）。script_2 で同名 `bank` を定義しても同じ `bank` に入る | する |
| 24 | func の自由変数が定義元ファイルではなく呼び出し側スクリプトで解決される | 上の script_1 の後に script_2: `var bonus = 1000;` を実行し、(1) `handle_remote_call("bank", "deposit", [1])`、(2) script_2 内で `bank:deposit(1);`、(3) `bonus` の無い script_3 から `bank:deposit(1);` | 3 通りとも `script_1.bonus` を読み balance = 2 | (1) 1001、(2) 1001、(3) `undefined variable 'bonus'` | する。うぇね決定（2026-12-17）: 定義したファイルで静的に解決する |

#23 の補足（うぇね決定 2026-12-17）: 複数ファイルで 1 つのメモリ空間を使うときは各ファイルで同じ `//! muton:boundary` を指定する。その中で名前が衝突したら、後から読み込んだスクリプトの読み込み時にエラーとする。`63eabe4` の現状: `//! muton:boundary my.app` の 2 本目で `var bonus = 1000;` を宣言すると、エラーにならず `my.app.bonus` が 1000 に上書きされる。同じ 2 本目で `bank { var balance = 9; }` も定義したが、エラーにならず、ルートの `bank.balance` は 0 のまま。

#23 #24 の保証テスト: `crates/mutonse/src/name_resolution_tests.rs`（20 件）。仕様どおりに動く 9 件は通常の `cargo test` で実行し、未対応の 11 件は `#[ignore = "KNOWN_ISSUES #23/#24 ..."]` を付けている。全件の確認は `cargo test -p mutonse name_resolution -- --include-ignored`。直したら該当テストの `#[ignore]` を外す。

#23 #24 の名前解決規則（うぇね決定 2026-12-17）: 短い名前は「現在のバウンダリー → ファイルバウンダリー → ローカルバウンダリー（兄弟のファイルバウンダリーを含む）」の順に探す。func の自由変数は定義した位置から辿る。複数のファイルが同名のバウンダリー（例: `bank`）を定義すること自体は許可。短い名前の参照が一意に決まらないときは、呼び出し時にエラーとし、完全修飾名（`mutonse.local.script_1.bank`）での指定を求める。

## 仕様変更で生じた未実装（2026-12-19、ADR-018、master `47421a2`）

| # | 障害 | 再現スクリプト | 期待（ADR-018） | `47421a2` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 26 | `strict` が変数宣言の修飾子として未実装。ブロック修飾子の `strict` が受理される | `tests/syntax/strict_var_ok.mtn`、`tests/syntax/strict_block_removed.mtn`、`tests/syntax/strict_const_rejected.mtn`、`tests/functional/concurrency/strict_var.mtn` | `strict var` を受理し、strict 変数に触るブロックは読み書きとも排他ロックを確定まで保持。`strict { }` と `strict const` は構文エラー | `strict var` は `ParseError: block modifier must be followed by a block or control statement, found 'var'`。`strict { }` は受理される | する（4 件とも FAIL） |

#26 の補足: write skew の防止（別スクリプトが strict 変数を読んで別バウンダリーへ書く処理の逐次化）は `tests/run.sh` では再現できないため、実装時に Rust（`Engine` を 2 スレッドから呼ぶ）で試験を追加する。ロックは `lock.rs` の既存の排他・意図ロックで表現できる（strict 変数に排他、親バウンダリーに意図）。

## 優先度と対応版（2026-12-18 振り分け、master `0564c3e`）

根拠は `docs/roadmap.md` の各版の実現条件・完了条件。

### P1: v0.2.0 で直す（完了条件「保証対象の結果が一致する」に直結）

| # | 障害 | 根拠 |
| :-- | :-- | :-- |
| 23, 24 | バウンダリーの配置、func 自由変数の解決 | v0.2.0「セルの入力と変更の反映を定める」。名前の解決先が呼び出し側で変わると、同じスクリプトで結果が一致しない |
| 27 | スクリプトの取り込み構文が未実装 | v0.2.0 に追加（うぇね決定 2026-12-19「破壊的な構文修正は初期に行う」）。`import "path"` の廃止を伴う破壊的変更。複数ファイルの名前解決（#23 #24）を Rust 以外のスクリプトから確かめる手段にもなる（P1 はうぇね了承 2026-12-19） |
| 13 | stdout がブロック終了まで出ず、bail で消える | v0.2.0「出力を観測できる時点、未回復エラーで停止した時点に残る状態を定める」 |
| 9 | `err.code` が `runtime.error` に潰れる | v0.2.0「一時障害と再試行の安全性を定める」。種類を区別できないと再試行の可否を判断できない |
| 12 | 深い再帰でプロセスが abort | v0.2.0「未回復エラーで停止した時点に残る状態」を定められない。v0.4.0 の常駐前提も崩す。まず捕捉可能なエラーにする（1 万段の達成は負荷目標として後でよい） |
| 14 | 整数オーバーフローが黙ってラップ | コンセプト保証（Fail-Fast）違反で、誤った値が確定する。修正範囲が小さい |
| 15（上限撤廃） | ループ上限 100 万／ブロック内 10 万（do-while 含む） | v0.2.0「意図した無限ループと ADR-014 の continue の意味は維持する」。固定上限は意味を変えている |
| 21（文書） | 解消済み。`docs/mutonse.md` 4.1 は PR #31（`56dcf69`）で「ロック取得後のスナップショットを読む」と依存辺の記述に修正 | コードは b1d66e5 で修正済みのため、#21 は完全に解消 |

### P2: v0.2.0 の完了条件の代表例で必要、または小さく直せる

| # | 障害 | 根拠 |
| :-- | :-- | :-- |
| 16 | バウンダリーを関数引数に渡せない | v0.2.0 完了条件「設定を検証してから反映し、失敗時には元の設定が残る例を既知の回避策なしで」。設定を ADR-012 のオプションバウンダリーで渡す書き方が回避策なしでは書けない |
| 17 | `obj.xs:push` | v0.2.0「代表例に必要な JSON・配列・文字列操作を優先」。バウンダリー内の配列更新は代表例で使う |
| 10 | bail のコードが終了コードにならない | v0.2.0「未回復エラーで停止した時点」を外から観測する手段。小さい |
| 11, 22 | 行番号なし、AST の Debug 表現 | 診断（v1.0.0「利用者自身が … 調べられる」、基本診断は前段階から備える）。小さい |
| 18 | `import ... as`、`use ... as`、`import` の位置制限 | 拡張トラックから v0.2.0 へ移した（うぇね決定 2026-12-19）。既存の書き方を壊さない追加の構文なので P2 とした（うぇね了承 2026-12-19） |
| 26 | `strict var` 未実装、ブロック `strict` が残る | v0.2.0「strict は … 粒度指定とは区別する」。同一スクリプト内の結果は依存辺で既に一致するので、完了条件の比較には影響しない。効くのは別スクリプトとの並行時（write skew）のため P2（うぇね了承 2026-12-19） |

### 将来の版の対応で解決が見込まれるもの

| # | 障害 | 解決する版 | 根拠 |
| :-- | :-- | :-- | :-- |
| 20 | 2,000 ブロックで遅い | v0.4.0＋v0.6.0 | 原因のうち ObjectGraph の全量クローンは v0.4.0「部分ビューや CoW・構造共有を導入し、コピー量を測る」、1 ブロック 1 OS スレッドは v0.6.0「実行資源に上限のあるワーカープール」で解消する |
| 15（暴走対策） | 上限撤廃後の無限ループの扱い | v0.6.0 | v0.6.0「協調的な実行切り替えとキャンセル」「意図的な無限ループと独立セルを同時に動かして独立セルが進む」。v0.2.0 では上限を外し、暴走検出・中断は v0.6.0 で入れる |
| 8 | try 内の `fs:write` がロールバック後も残る | 仕様どおり（うぇね判断 2026-12-19、ADR-019） | ロールバックが戻すのはエンジン内の未確定変更だけで、ファイル出力・ネットワーク・stdout などの外部 I/O は取り消さない。ファイル出力はどこで止まったかが情報になり、エンジンが保証できない取り消しは背負わない。取り消し可能なファイル操作が必要なら拡張機能（recoverable file stream など）で提供する。再現スクリプトは期待値を「ファイルが残る」に変えて PASS |
| 19 | トップレベル変数を書くブロックが逐次になる | 仕様どおり（うぇね判断 2026-12-18） | トップレベル変数はファイルバウンダリー（既定 warding）のメンバーなので逐次が正しい。実測でも warding の名前付きバウンダリーと同じ 0.15 秒、`unwarded` と別バウンダリーは 0.085 秒。並列にしたい場合は新設の `//! muton:unwarded`（未実装、#25）を使う |
| 25 | ファイルヘッダー `//! muton:warding` / `//! muton:unwarded` が未実装 | v0.2.0（P2） | 仕様に追加（うぇね決定 2026-12-18）。現状は `HeaderError: missing value for header directive 'muton:unwarded'` で停止。v0.2.0「unwarded は変数ごとのロックへ明示的に切り替え」の粒度指定をファイル単位でも使えるようにする |

### 軽微（仕様適合チェックで見つかったもの）

- ブロック内の do-while で `continue` の警告が作られない。CLI は警告を表示しない（ADR-014）
- 修飾なしの `:serialize` / `:restore` は、L4 に同名 func があってもファイル操作として扱う（コード読みのみ、未再現）

## 再確認の手順

```sh
cargo build --release -p muton-cli
tests/run.sh -n 20 concept functional/concurrency functional/basic   # 非決定的な #2 #5 #6 #21
tests/run.sh functional/error_handling syntax redundancy
tests/run.sh -n 1 performance load
```

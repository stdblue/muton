# 既知障害と再現スクリプトの対応表

障害対応の作業リストです。各障害に、再現できるスクリプトを対応付けています。

- 確認対象: develop `17a3dc2`（2026-12-19、v0.2.0 P1 全件解消済み）。過去の確認: `b285de9`（v0.1.3）、`b1d66e5`、`4cfa6b1`、`d6e2644`、`63eabe4`（v0.1.4 相当）。
- 確認環境: Linux x86_64（基準計測）/ Windows x86_64（develop `17a3dc2` 個別検証）、`cargo build --release -p muton-cli`
- 「再現」欄の回数は、同じスクリプトを続けて実行したときの結果の内訳です。非決定的な障害は `tests/run.sh -n 20` で確認してください。
- ★ は今回新しく追加した再現スクリプトです。
- 直したら、該当スクリプトの `// 状態:` を更新し、この表の「再現」欄を「解消（コミット）」に書き換えてください。
- あわせて [expected-failures.txt](expected-failures.txt)（CI が照合する既知 FAIL の一覧）から該当行を消してください。消し忘れると CI が「既知 FAIL が PASS になった」として失敗します。新しい障害を登録するときは逆に行を足します。

全体（[expected-failures.txt](expected-failures.txt) 基準）: ADR-026 の実装時点で 194 件中 193 PASS / **既知 FAIL 1 件**（将来版 #20）。過去の記録: v0.3.2 リリース準備の時点で 192 件中 191 PASS / **既知 FAIL 1 件**（将来版 #20）。過去の記録: `feat/json-array`（#29 解消）の時点で 181 件中 180 PASS / **既知 FAIL 1 件**（将来版 #20）。過去の記録: v0.3.1 リリース準備の時点で 181 件中 179 PASS / 既知 FAIL 2 件（将来版 #20、JSON 拡充待ち #29）。過去の記録: `fix/v0.2.5`（#30、#32〜#35 解消）の時点で 171 件中 169 PASS / **既知 FAIL 2 件**（将来版 #20、JSON 拡充待ち #29）。過去の記録: ADR-022（#31 解消）と棚卸しの障害登録（#32〜#35）の時点で 171 件中 164 PASS / 既知 FAIL 7 件（#20、#29、#30、#32〜#35）。v0.2.3 リリース準備（PR #47）の時点で 156 件中 153 PASS / 既知 FAIL 3 件。以前の記録: develop `426b682` ＋ #28 修正の時点で 124 件中 123 PASS / 既知 FAIL 1 件（将来版 #20）。v0.2.0 の P1・P2 課題は全件解消済み（P2 の最後の #11・#22 は `426b682`）。`426b682` 単体では `err_diagnostic_defaults` が #11 の span 付与で期待値とずれて新しい FAIL になっていたため、期待値を `e.span.line` の確認に改めた。

`b1d66e5` で解消: #1、#2、#5、#6、#21（コード側。`docs/mutonse.md` 4.1 の記述は PR #31（`56dcf69`）で修正し、#21 は完全に解消）。下表の解消行は 100 回実行して全回一致を確認した結果です。

`4cfa6b1` で解消: #3。再現スクリプト 8 本を各 50 回実行して全回一致。

`d6e2644` で解消: #4。再現スクリプトを 50 回実行して全回一致。ただし `performance/fib25` が 0.30 秒 → 0.40 秒（約 1.3 倍）に遅くなった（`.limit` 1.0 秒以内なので PASS）。

`63eabe4` で解消: #7。再現スクリプトを 50 回実行して全回一致（古いファイルが残っている状態でも 20 回中 20 回一致）。

`develop`（v0.2.0）で解消: #23・#24（`dfcc63b`）、#25・#27（`5151f2e`）、#14（`82785bf`）、#13（`a9a5f24`）、#18（`107aee0`）、#9（`f7c4378`）、#12（`b966a21`）、#15 上限撤廃（`17a3dc2`）。#10 は仕様どおりと判断（`e1d3e88`、任意終了コードは派生 Issue #38）。

## A. データ消失・非決定（並列の正しさ）

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 1 | func 経由の副作用がロック外で更新され、加算が消える | `tests/concept/seq_equiv_func_effect.mtn`<br>`examples/llm/func_effect_in_blocks.mtn` | 20<br>5 | 100 回中 100 回 20<br>100 回中 100 回 5 | 解消（b1d66e5） |
| 2 | WAR（読んでから書く）の順序が非決定 | `tests/concept/seq_equiv_war.mtn`<br>`examples/llm/read_then_write_order.mtn` | 10 | 100 回中 100 回 10（両方） | 解消（b1d66e5） |
| 3 | ブロック内 for/foreach・入れ子 var が外側変数を収集しない。単純名は `undefined variable`、修飾パスは書き込みが黙って消える | 単純名: `tests/functional/concurrency/block_for_outer_var.mtn`、`block_foreach_outer_var.mtn`、`nested_var_init_reads_outer.mtn`、`tests/concept/seq_equiv_mixed_blocks.mtn`、`examples/llm/loop_in_block.mtn`<br>修飾パス: `tests/functional/concurrency/independent_boundary_loops.mtn`、`same_boundary_loops.mtn`、`tests/load/many_boundaries_200.mtn` | 外側変数に反映 | 8 本とも 50 回中 50 回正しい値 | 解消（4cfa6b1） |
| 4 | func 本体の自由変数が [in] に入らない | `tests/functional/concurrency/func_free_var.mtn` | 外側変数を読める | 50 回中 50 回 `6` | 解消（d6e2644） |
| 5 | for/while 内の `:push` が消える | `tests/concept/seq_equiv_message_mutation.mtn`（1000 回）<br>`tests/functional/basic/array_push_in_loop.mtn`（2 万回）<br>`examples/llm/push_in_for_loop.mtn`（4 回） | 1000 / 20000 / 4 | 100 回中 100 回正しい値（3 本とも） | 解消（b1d66e5） |
| 6 | `freeze` 後も書き込みが通る | `tests/concept/freeze_blocks_write.mtn`<br>`examples/llm/freeze.mtn` | `rejected` / `1 true` | 100 回中 100 回正しい結果（両方） | 解消（b1d66e5） |
| 7 | serialize→restore の順序が不定（restore が書き出しより先に走る） | `tests/redundancy/serialize_file_roundtrip.mtn` | `5a` | 50 回中 50 回 `5a` | 解消（63eabe4） |

## B. トランザクション / エラー処理

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 8 | （仕様どおりと判断。下の「優先度と対応版」を参照）try のロールバック後も try 内で `fs:write` したファイルが残る | `tests/concept/rollback_external_fs.mtn` | ファイルが残る（ADR-019。旧期待は `false`） | 毎回残る | 仕様どおり（障害ではない） |
| 9 | `err.code` が `runtime.error` に潰れる | `tests/functional/error_handling/err_codes_distinguish_kinds.mtn`<br>`examples/llm/err_code_kinds.mtn` | 種類ごとに別コード | `math.division_by_zero` / `type.mismatch` 等に分離（`true`） | 解消（f7c4378） |
| 10 | （仕様どおりと判断。2026-12-19 明確化）`bail` の `user_code` は終了コードにならない | ★`tests/functional/error_handling/bail_exit_code.mtn`<br>`tests/redundancy/stdout_before_bail.mtn` | 終了コード 1（ADR-010 明確化。任意の終了コードでのスクリプト離脱は派生 Issue #38 `muton.script:exit(code)`、v0.4.1 で実装） | 毎回 1 | 仕様どおり（障害ではない） |
| 11 | 実行時エラーに行番号が出ない | ★`tests/functional/error_handling/runtime_error_line_number.mtn`<br>`tests/concept/failfast_undefined_function_message.mtn`（#22 と複合） | stderr に `5:` / `2:` | `RuntimeError at 5:...: division by zero`、`err.span.line` / `err.span.col` 公開 | 解消（`executor.rs`） |

## C. 実行環境・安定性

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 12 | 深い再帰で stack overflow、プロセスが abort | `tests/functional/basic/recursion_depth_1000.mtn`<br>`tests/redundancy/recursion_overflow_catchable.mtn`<br>`tests/load/deep_recursion_10000.mtn` | 完走 / recover で捕捉 | `1000` / `recovered` / `10000`（明示的ヒープコールスタック + `MAX_CALL_DEPTH = 16384`） | 解消（b966a21） |
| 13 | stdout がブロック終了まで出ず、bail 前の出力が消える | `tests/redundancy/stdout_before_bail.mtn`<br>`examples/llm/stdout_before_bail.mtn` | `a` が出る | 毎回 `a` を即時出力 | 解消（a9a5f24） |
| 14 | 整数オーバーフローが黙ってラップ | `tests/functional/basic/int_overflow_fail_fast.mtn` | `overflow` | `overflow`（`math.overflow` で Fail-Fast） | 解消（82785bf） |
| 15 | ループ上限が固定値（100 万、ブロック内 10 万） | `tests/functional/basic/loop_no_fixed_limit.mtn`<br>`tests/load/long_loop_10m.mtn`<br>`tests/functional/basic/nested_loop_no_fixed_limit.mtn` | 完走 | 固定上限撤廃・定期 `yield_now`（1,024 回ごと）で完走 | 解消（17a3dc2。暴走検出・中断は v0.6.0） |

## D. 言語機能の未実装

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 16 | バウンダリーを値として関数の引数に渡せない（ADR-012） | ★`tests/functional/basic/boundary_as_func_arg.mtn`<br>`examples/llm/option_boundary_argument.mtn`（契約付き） | 9000 | 値コピー渡し（`BoundarySnapshot`）＋仮引数 `contract` 検証で PASS | 解消（`executor.rs` ADR-012） |
| 17 | `obj.xs:push(v)` でバウンダリー内の配列に追加できない | ★`tests/functional/basic/boundary_array_push.mtn` | 2 | `2`（バウンダリー変数の配列初期値を保持） | 解消（`ir.rs` / `scheduler.rs`） |
| 18 | `import ... as`、`use ... as` が構文エラー（`import "path"` は ADR-015 改訂で廃止。#27 を参照）。バウンダリー宣言の中の `import` が受理される（ADR-003 改訂でファイル直下だけ） | ★`tests/syntax/import_alias_ok.mtn`<br>★`tests/syntax/use_alias_ok.mtn`<br>`tests/syntax/use_in_block_ok.mtn`<br>`tests/syntax/import_in_boundary_rejected.mtn`<br>`examples/llm/import_alias.mtn`<br>（`tests/syntax/import_in_block_rejected.mtn` は現状でも PASS） | parse 成功 / 拒否 | 静的エイリアス展開・配置/順序チェックで PASS | 解消（107aee0） |
| 27 | スクリプトの取り込み構文 `warding` / `unwarded <name> "<path>";`（ADR-015 5 章、2026-12-19）が未実装 | `tests/syntax/include_warding_ok.mtn`、`tests/syntax/include_unwarded_ok.mtn`、`tests/syntax/include_in_block_ok.mtn`（受理）<br>`tests/syntax/import_path_rejected.mtn`、`include_requires_granularity.mtn`、`include_no_contract.mtn`（拒否） | 受理 / 拒否 | 全件期待通り PASS | 解消（5151f2e） |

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
| 22 | 未定義関数のエラーに AST の Debug 表現が出る | `tests/concept/failfast_undefined_function_message.mtn` | `nosuch` と行番号を含み `Expr {` を含まない | `RuntimeError at 2:...: undefined function 'nosuch'` | 解消（`executor.rs`） |

## 仕様適合チェックで見つかった障害（2026-12-17、`63eabe4`）

`tests/run.sh` は 1 ファイル単位のため、複数スクリプトを同じエンジンで続けて実行する再現は Rust（`Engine::run_source` を 2 回呼ぶ）で行った。

| # | 障害 | 再現手順 | 期待（ADR-015「1 ファイル＝1 バウンダリー」、仕様 5.4 内→外解決） | `63eabe4` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 23 | ファイル内で宣言したバウンダリーがファイルバウンダリーの下ではなくルートに置かれる | script_1: `var bonus = 1;` `bank { var balance = 0; func deposit(n) { balance += n + bonus; } }` | `script_1.bank.balance` | `script_1.bank.balance`（衝突時は `name.collision`） | 解消（dfcc63b） |
| 24 | func の自由変数が定義元ファイルではなく呼び出し側スクリプトで解決される | 上の script_1 の後に script_2: `var bonus = 1000;` を実行し、(1) `handle_remote_call("bank", "deposit", [1])`、(2) script_2 内で `bank:deposit(1);`、(3) `bonus` の無い script_3 から `bank:deposit(1);` | 3 通りとも `script_1.bonus` を読み balance = 2 | 定義元の `origin_boundary` で静的解決 | 解消（dfcc63b） |

#23 の補足（うぇね決定 2026-12-17）: 複数ファイルで 1 つのメモリ空間を使うときは各ファイルで同じ `//! muton:boundary` を指定する。その中で名前が衝突したら、後から読み込んだスクリプトの読み込み時にエラーとする。`63eabe4` の現状: `//! muton:boundary my.app` の 2 本目で `var bonus = 1000;` を宣言すると、エラーにならず `my.app.bonus` が 1000 に上書きされる。同じ 2 本目で `bank { var balance = 9; }` も定義したが、エラーにならず、ルートの `bank.balance` は 0 のまま。

#23 #24 の保証テスト: `crates/mutonse/src/name_resolution_tests.rs`（20 件）。全 20 件が通常の `cargo test` で PASS（`#[ignore]` なし）。

#23 #24 の名前解決規則（うぇね決定 2026-12-17）: 短い名前は「現在のバウンダリー → ファイルバウンダリー → ローカルバウンダリー（兄弟のファイルバウンダリーを含む）」の順に探す。func の自由変数は定義した位置から辿る。複数のファイルが同名のバウンダリー（例: `bank`）を定義すること自体は許可。短い名前の参照が一意に決まらないときは、呼び出し時にエラーとし、完全修飾名（`mutonse.local.script_1.bank`）での指定を求める。

## 仕様変更で生じた未実装（2026-12-19、ADR-018、master `47421a2`）

| # | 障害 | 再現スクリプト | 期待（ADR-018） | `47421a2` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 26 | `strict` が変数宣言の修飾子として未実装。ブロック修飾子の `strict` が受理される | `tests/syntax/strict_var_ok.mtn`、`tests/syntax/strict_block_removed.mtn`、`tests/syntax/strict_const_rejected.mtn`、`tests/functional/concurrency/strict_var.mtn` | `strict var` を受理し、strict 変数に触るブロックは読み書きとも排他ロックを確定まで保持。`strict { }` と `strict const` は構文エラー | 全 4 件期待通り PASS＋write skew 防止単体テスト追加 | 解消（ADR-018） |

#26 の補足: write skew の防止（別スクリプトが strict 変数を読んで別バウンダリーへ書く処理の逐次化）は `tests/run.sh` では再現できないため、実装時に Rust（`Engine` を 2 スレッドから呼ぶ）で試験を追加する。ロックは `lock.rs` の既存の排他・意図ロックで表現できる（strict 変数に排他、親バウンダリーに意図）。

## v0.2.0 コンセプト適合確認で見つかった障害（2026-12-19、develop `426b682`）

| # | 障害 | 再現スクリプト | 期待（ADR-015 5.6-4） | `426b682` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 28 | func 内で短い名前で取り込んだスクリプト（自動変数）の func を呼ぶと、取り込み先の変数が見えない。呼び出し先から戻ると呼び出し元の取り込み済み func も消える | `tests/functional/basic/include_in_func_auto_var.mtn`<br>`tests/functional/basic/include_in_func_rollback.mtn` | `122 122` / `2`、`1` | `undefined variable '__arg.t.n'`（ブロック内・親を明示した名前の取り込みは正常） | 解消（呼び出し時に呼び出し元の取り込み名前空間を引き継ぎ、戻るときに書き戻す。`executor.rs` `push_call_frame` / `pop_call_frame`） |

#28 の補足: 原因は、func 呼び出しのたびに呼び出し元の自動変数（`__arg.*`）を退避する処理が、取り込み名前空間 `__arg.<name>.*` も退避していたこと。取り込み先の func を呼ぶときだけ、その名前空間を呼び出し先から見えるまま残す。取り込み先の func の仮引数名が取り込み名と同じ場合は `name.collision` で止める。取り込み用のスクリプトは各フォルダーの `fixtures/` に置き、`tests/run.sh` は `fixtures/` を単独では実行しない。

## v0.2.2 確認で見つかった障害（2026-12-20、develop `4b63d6b`）

| # | 障害 | 再現スクリプト | 期待 | `4b63d6b` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 29 | JSON 配列の要素になっているオブジェクトが、JSON 文字列のまま配列に入る。`r.age` で読めず、`to_json` で書き戻すとエスケープされた文字列になり、JSON の形がエラーなしに変わる | `tests/functional/io_stdlib/json_array_of_objects.mtn` | 往復で `"rows":[{"age":30,"name":"a"}, ...]` のまま | `"rows":[{"age":30,"name":"a"}, ...]`、`r.name r.age` は `a 30` | 解消（`feat/json-array`: `muton.json` 隔離センチネル `\u{0000}muton.json.OBJ:` で保持。空オブジェクト `{}` も往復保持） |
| 30 | 空のバウンダリー `o { }` に、添字代入 `o["b"] = v` と func 内の `o.b = v` でメンバーを追加できない（直接の `o.b = v` は v0.2.3 で修正済み） | `tests/functional/basic/empty_boundary_index_and_func_write.mtn` | `3 5` | `3 5` | 解消（`fix/v0.2.5`: `resolve_object_base` / `build_static_name_map` で `declared_boundaries` を参照） |

#29 の補足: 解消後、要素を文字列として使うと内部印が見える退行があり、v0.3.2 で修正した（`json_object_element_text.mtn`）。以下は解消前の記録。原因は `crates/mutonse/src/native.rs` の `json_node_to_value` が、配列の要素の `JsonNode::Object` を `Value::str(JSON テキスト)` にしていること。`Value`（`value.rs`）には入れ子のマップを表す型が無い。トップレベルとネストしたオブジェクトは `o.meta.n` のようにメンバーへ展開されるので影響しない。回避策は、要素ごとに `o.rows[0] >> r:load_json;` と読み直すこと。v0.2.2 の完了条件「JSON 配列の絞り込み」の代表例（`tests/concept/array_pipeline_seq_equiv`）は、行を配列の配列で表している。

#30 の補足: 直接の `o.b = v` は、v0.2.1 の「宣言していない名前への代入を禁止」（ADR-020 4-3）で空のバウンダリーを「存在しない」と判定して止まる退行になっていた。宣言されたバウンダリーを `FuncRegistry.declared_boundaries` に登録し、v0.2.3 で修正した（`tests/functional/basic/empty_boundary_member_add.mtn`）。添字代入と func 内の代入は v0.2.0 でも止まっており、別の経路で空のバウンダリーを見つけられていない。

## 言語機能の棚卸しで見つかった障害（2026-12-20、develop `5bd02b8`）

| # | 障害 | 再現スクリプト | 期待 | `5bd02b8` での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 31 | バウンダリー宣言の中の初期値が式（`var x = 2 * 3;`、`var x = base;`、`var s:string = "x" + "y";`）だと黙って整数 `0` になり、宣言の中の代入・`if`・`for`・`stdout <<` は黙って捨てられる。`a { var x = 0; } a { x = 5; }` の開き直しも同じ | `tests/functional/basic/boundary_decl_init_expr.mtn`<br>`tests/functional/basic/boundary_decl_statements.mtn`<br>`tests/concept/boundary_decl_source_order.mtn`<br>`tests/concept/boundary_decl_const_after_init.mtn`<br>`tests/functional/error_handling/boundary_decl_init_type_mismatch.mtn`<br>`tests/functional/concurrency/boundary_decl_parallel.mtn`<br>`tests/performance/boundary_decl_parallel.mtn` | 式を評価し、文を実行する（ADR-022、うぇね決定 2026-12-20） | `0` / 文が実行されない | 解消（ADR-022。宣言の中身を初期化 func に変換し、宣言の位置で 1 セルとして呼ぶ。宣言より前の参照は実行前にエラー、ADR-022 2.6） |
| 32 | 配列への `:count` が要素数ではなく `1` を返す。`muton.collection` の `size` も `1`。`:len` は正しい | `tests/functional/basic/array_count_message.mtn` | `3 3 3` | `3 3 3` | 解消（`fix/v0.2.5`: L5 `:count` および `MsgValueFallback` で `Value::Array` の長さを返却） |
| 33 | バウンダリーの中の `func` から、同じバウンダリーの別の `func` を短い名前 `inc()` で呼ぶと `undefined function`。`c:inc;` と書けば通る。変数は 3 章の解決順どおり自分のメンバーを先に探すが、func の呼び出しには適用されていない | `tests/functional/basic/boundary_func_sibling_call.mtn` | `2` | `2` | 解消（`fix/v0.2.5`: 案 A。`module_scope` の兄弟 `func` を優先解決＋IR 副作用追跡、`docs/muton-script.md` 明記） |
| 34 | `func` の中の名前付き `func` 宣言（`func inner(y) { ... }`）が、「lambda expressions are only allowed in call argument positions」という取り違えたエラー文になる | `tests/syntax/nested_func_decl_message.mtn` | 入れ子の func 宣言は書けない、という趣旨のエラー | 入れ子の `func` 宣言不可エラー | 解消（`fix/v0.2.5`: `parse_stmt` で `KwFunc` + 識別子を専用メッセージで拒否） |
| 35 | 型を宣言したバウンダリーのメンバー（`a { var s:string = ""; }`）へ、宣言の外から別の型を代入できる（`a.s = 1;`、バウンダリーの func の中の `s = 1;`）。トップレベルの `var a:integer` は止まる | `tests/functional/basic/typed_boundary_member_write.mtn` | `type.mismatch` が 2 回 | `type.mismatch` が 2 回 | 解消（`fix/v0.2.5`: `FuncRegistry.member_type_constraints` を `AssignRhs` で常時検査） |

#31 の補足: 原因は 2 か所。`crates/mutonse/src/scheduler.rs` が初期値をリテラル・単項マイナス・配列リテラルしか評価せず、それ以外を `Value::Int(0)` にしていたこと。`crates/muton-lang/src/ir.rs` の `collect_module` が `var` 以外の文を `Item::Stmt(_) => {}` で捨てていたこと。`grammar.ebnf` の `module_decl` は `item*` で文を許していた。

## v0.4 前の確認で見つかった障害（2027-01-01、develop `3e318a4`）

| # | 障害 | 再現スクリプト | 状態 |
| :-- | :-- | :-- | :-- |
| 64（Issue） | 深い入れ子の JSON・`:restore` のデータで処理系ごと異常終了する | `tests/functional/error_handling/nesting_limit_data.mtn` | 解消（v0.3.2、上限 1,000 段） |
| 65（Issue） | 深い入れ子のスクリプトや、実行中に作った深い配列で処理系ごと異常終了する | `tests/syntax/nesting_too_deep.mtn`<br>`tests/functional/error_handling/nesting_limit_data.mtn` | 解消（v0.3.2、構文 200 段・連鎖 1,000 個・値 1,000 段） |
| — | `:restore` / `load_json` が型宣言を無視する | `tests/functional/error_handling/restore_type_check.mtn` | 解消（v0.3.2） |
| — | JSON の `.` を含むキーが入れ子に変わり、`.` と空文字のキーが消え、`=` を含むと止まる | `tests/functional/io_stdlib/json_special_keys.mtn` | 解消（v0.3.2） |
| — | JSON の `\uXXXX` の 2 つ組が黙って消える | `tests/functional/io_stdlib/json_unicode_escape.mtn` | 解消（v0.3.2） |
| — | 配列の入れ子が 49 段前後を超える値は、状態ファイルと `:serialize("binary")` に書けるが読み戻せない（Protobuf の再帰上限）。状態ファイルでは全体が復元されない | `tests/functional/io_stdlib/serialize_binary_deep.mtn`、`crates/mutonse/src/state_file.rs` | 解消（v0.4.0、ADR-026） |
| — | `loop` の中の `const` が 2 周目でエラーになり、終わった `loop` の `const` が次の `loop` の同名の `const` を妨げる | `tests/functional/basic/const_in_loop.mtn` | 解消（v0.4.0） |
| — | ファイル直下や取り込んだスクリプトの `var t:integer` は、宣言したセルの外（別の `{}`、REPL の次の行）から違う型を代入できる。状態ファイルにも型が残らない。バウンダリーのメンバーは止まる | `tests/functional/error_handling/typed_var_from_other_block.mtn` | 解消（v0.4.1） |
| — | 取り込んだスクリプトの直下の `stdout` 出力が、前後の `{}` の出力と順不同になる（`{ stdout << "x"; } warding i "y.mtn"; { stdout << "z"; }` で、30 回中 17 回 `xyz` 以外）。取り込みのブロックの `[out]` に `stdout` が入らない | なし（2027-01-02 に手動で確認） | 未対応 |

## 優先度と対応版（2026-12-18 振り分け、master `0564c3e`）

根拠は `docs/roadmap.md` の各版の実現条件・完了条件。

### P1: v0.2.0 で直す（完了条件「保証対象の結果が一致する」に直結）

| # | 障害 | 根拠 |
| :-- | :-- | :-- |
| 23, 24 | 解消済み（`dfcc63b`） | v0.2.0「セルの入力と変更の反映を定める」。バウンダリーの配置、func 自由変数の静的解決、衝突チェック |
| 27 | 解消済み（`5151f2e`） | v0.2.0 に追加。スクリプトの取り込み構文 `warding` / `unwarded <name> "<path>";`（#25 と同時実装） |
| 13 | 解消済み（`a9a5f24`） | v0.2.0「出力を観測できる時点、未回復エラーで停止した時点に残る状態を定める」。即時出力・ロールバック時も保持 |
| 9 | 解消済み（`f7c4378`） | v0.2.0「一時障害と再試行の安全性を定める」。`executor.rs` / `native.rs` の構造化 `err.code` 付与 |
| 12 | 解消済み（`b966a21`） | 明示的ヒープコールスタック VM + `MAX_CALL_DEPTH = 16384`（`runtime.stack_overflow` で捕捉可能、1 万段完走） |
| 14 | 解消済み（`82785bf`） | 整数オーバーフロー・シフト範囲外を `math.overflow` で Fail-Fast |
| 15（上限撤廃） | 解消済み（`17a3dc2`） | 固定反復上限（100 万／10 万）を撤廃し定期 `yield_now`（1,024 回ごと）に統一。暴走検出・中断は v0.6.0 |
| 21（文書） | 解消済み（`b1d66e5` / `56dcf69`） | `docs/mutonse.md` 4.1 の記述を修正し完全に解消 |

### P2: v0.2.0 の完了条件の代表例で必要、または小さく直せる

| # | 障害 | 根拠 |
| :-- | :-- | :-- |
| 16 | バウンダリーを関数引数に渡せない | v0.2.0 完了条件「設定を検証してから反映し、失敗時には元の設定が残る例を既知の回避策なしで」。設定を ADR-012 のオプションバウンダリーで渡す書き方が回避策なしでは書けない |
| 17 | `obj.xs:push` | v0.2.0「代表例に必要な JSON・配列・文字列操作を優先」。バウンダリー内の配列更新は代表例で使う |
| 10 | 仕様どおり（`e1d3e88`） | 未捕捉 `bail` の終了コードは常に `1`（任意終了コードでの離脱は派生 Issue #38 `muton.script:exit(code)`、v0.4.1 で実装） |
| 11, 22 | 行番号なし、AST の Debug 表現 | 診断（v1.0.0「利用者自身が … 調べられる」、基本診断は前段階から備える）。小さい |
| 18 | 解消済み（`107aee0`） | `import ... as`、`use ... as`、`import` の位置・順序制限 |
| 26 | `strict var` 未実装、ブロック `strict` が残る | v0.2.0「strict は … 粒度指定とは区別する」。同一スクリプト内の結果は依存辺で既に一致するので、完了条件の比較には影響しない。効くのは別スクリプトとの並行時（write skew）のため P2（うぇね了承 2026-12-19） |

### 将来の版の対応で解決が見込まれるもの

| # | 障害 | 解決する版 | 根拠 |
| :-- | :-- | :-- | :-- |
| 20 | 2,000 ブロックで遅い | v0.4.0＋v0.6.0 | 原因のうち ObjectGraph の全量クローンは v0.4.0「部分ビューや CoW・構造共有を導入し、コピー量を測る」、1 ブロック 1 OS スレッドは v0.6.0「実行資源に上限のあるワーカープール」で解消する |
| 15（暴走対策） | 上限撤廃後の無限ループの扱い | v0.6.0 | v0.6.0「協調的な実行切り替えとキャンセル」「意図的な無限ループと独立セルを同時に動かして独立セルが進む」。v0.2.0 では上限を外し、暴走検出・中断は v0.6.0 で入れる |
| 8 | try 内の `fs:write` がロールバック後も残る | 仕様どおり（うぇね判断 2026-12-19、ADR-019） | ロールバックが戻すのはエンジン内の未確定変更だけで、ファイル出力・ネットワーク・stdout などの外部 I/O は取り消さない。ファイル出力はどこで止まったかが情報になり、エンジンが保証できない取り消しは背負わない。取り消し可能なファイル操作が必要なら拡張機能（recoverable file stream など）で提供する。再現スクリプトは期待値を「ファイルが残る」に変えて PASS |
| 19 | トップレベル変数を書くブロックが逐次になる | 仕様どおり（うぇね判断 2026-12-18） | トップレベル変数はファイルバウンダリー（既定 warding）のメンバーなので逐次が正しい。実測でも warding の名前付きバウンダリーと同じ 0.15 秒、`unwarded` と別バウンダリーは 0.085 秒。並列にしたい場合は新設の `//! muton:unwarded`（未実装、#25）を使う |
| 25 | ファイルヘッダー `//! muton:warding` / `//! muton:unwarded` | 解消済み（`5151f2e`、#27 と同時実装） | ファイル単位での `warding` / `unwarded` 粒度指定と上書き警告に対応 |

### 軽微（仕様適合チェックで見つかったもの）

- ブロック内の do-while で `continue` の警告が作られない。CLI は警告を表示しない（ADR-014）
- 修飾なしの `:serialize` / `:restore` は、L4 に同名 func があってもファイル操作として扱う（コード読みのみ、未再現）
- バウンダリーの func から同じバウンダリーの別の func を短い名前で呼べない（`bank { func a() { b(); } func b() { } }` の `bank:a()` が `undefined function 'b'`）。取り込んだスクリプト内の func 同士でも同じ。v0.1.4 から同じ挙動で、func 呼び出し（メッセージではない）の名前解決順が仕様に書かれていない（2026-12-19 確認、未登録）

## 再確認の手順

```sh
cargo build --release -p muton-cli
tests/run.sh -n 20 concept functional/concurrency functional/basic   # 非決定的な #2 #5 #6 #21
tests/run.sh functional/error_handling syntax redundancy
tests/run.sh -n 1 performance load
```

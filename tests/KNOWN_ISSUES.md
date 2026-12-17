# 既知障害と再現スクリプトの対応表

障害対応の作業リストです。各障害に、再現できるスクリプトを対応付けています。

- 確認対象: master `b285de9`（2026-12-17）。`crates/` は v0.1.3（`2da5678`）から変更なし。`develop/v0.2.0` ブランチは master の祖先（v0.1.1）で、新しい修正は含みません。
- 確認環境: Linux x86_64、4 コア、`cargo build --release -p muton-cli`
- 「再現」欄の回数は、同じスクリプトを続けて実行したときの結果の内訳です。非決定的な障害は `tests/run.sh -n 20` で確認してください。
- ★ は今回新しく追加した再現スクリプトです。
- 直したら、該当スクリプトの `// 状態:` を更新し、この表の「再現」欄を「解消（コミット）」に書き換えてください。

全体: `tests/` 111 件中 77 PASS / 34 FAIL（34 件はすべて下表のどれかに対応）。

## A. データ消失・非決定（並列の正しさ）

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 1 | func 経由の副作用がロック外で更新され、加算が消える | `tests/concept/seq_equiv_func_effect.mtn`<br>`examples/llm/pending/func_effect_in_blocks.mtn` | 20<br>5 | 13〜18 に分散（20 回中 20 回不一致）<br>1〜4 に分散（20 回中 20 回不一致） | する |
| 2 | WAR（読んでから書く）の順序が非決定 | `tests/concept/seq_equiv_war.mtn`<br>`examples/llm/pending/read_then_write_order.mtn` | 10 | 10 が 11 回、20 が 9 回<br>10 が 16 回、20 が 4 回 | する（非決定） |
| 3 | ブロック内 for/foreach・入れ子 var が外側変数を収集しない。単純名は `undefined variable`、修飾パスは書き込みが黙って消える | 単純名: `tests/functional/concurrency/block_for_outer_var.mtn`、`block_foreach_outer_var.mtn`、`nested_var_init_reads_outer.mtn`、`tests/concept/seq_equiv_mixed_blocks.mtn`、`examples/llm/pending/loop_in_block.mtn`<br>修飾パス: `tests/functional/concurrency/independent_boundary_loops.mtn`、`same_boundary_loops.mtn`、`tests/load/many_boundaries_200.mtn` | 外側変数に反映 | 単純名: 毎回 `undefined variable`<br>修飾パス: 毎回 0 | する |
| 4 | func 本体の自由変数が [in] に入らない | `tests/functional/concurrency/func_free_var.mtn` | 外側変数を読める | 毎回 `undefined variable 'c'` | する |
| 5 | for/while 内の `:push` が消える | `tests/concept/seq_equiv_message_mutation.mtn`（1000 回）<br>`tests/functional/basic/array_push_in_loop.mtn`（2 万回）<br>`examples/llm/pending/push_in_for_loop.mtn`（4 回） | 1000 / 20000 / 4 | 20 回中 20 回 0<br>毎回 0<br>0 が 18 回、4 が 2 回 | する（回数が多いと常に 0） |
| 6 | `freeze` 後も書き込みが通る | `tests/concept/freeze_blocks_write.mtn`<br>`examples/llm/pending/freeze.mtn` | `rejected` / `1 true` | 20 回中: `2 false` 11 回、`2 true` 4 回、正しい結果 5 回<br>20 回中: `2 false` 4 回、`2 true` 7 回、正しい結果 9 回 | する（非決定）。`is_frozen` が false になる場合もある |
| 7 | serialize→restore の順序が不定（restore が書き出しより先に走る） | `tests/redundancy/serialize_file_roundtrip.mtn` | `5a` | 毎回 `restore argument is neither a recognized serialized payload ...` | する |

## B. トランザクション / エラー処理

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 8 | try のロールバック後も try 内で `fs:write` したファイルが残る | `tests/concept/rollback_external_fs.mtn` | `false` | 毎回 `true` | する |
| 9 | `err.code` が `runtime.error` に潰れる | `tests/functional/error_handling/err_codes_distinguish_kinds.mtn`<br>`examples/llm/pending/err_code_kinds.mtn` | 種類ごとに別コード | 毎回 `false`（同じコード） | する |
| 10 | `bail` のコードが終了コードにならない | ★`tests/functional/error_handling/bail_exit_code.mtn`<br>`tests/redundancy/stdout_before_bail.mtn`（#13 と複合） | 終了コード 7 / 3 | 毎回 1 | する |
| 11 | 実行時エラーに行番号が出ない | ★`tests/functional/error_handling/runtime_error_line_number.mtn`<br>`tests/concept/failfast_undefined_function_message.mtn`（#22 と複合） | stderr に `5:` / `2:` | `RuntimeError: division by zero` のみ | する（ParseError には行・列が出る） |

## C. 実行環境・安定性

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 12 | 深い再帰で stack overflow、プロセスが abort | `tests/functional/basic/recursion_depth_1000.mtn`<br>`tests/redundancy/recursion_overflow_catchable.mtn`<br>`tests/load/deep_recursion_10000.mtn` | 完走 / recover で捕捉 | 毎回 exit 134（`has overflowed its stack`） | する |
| 13 | stdout がブロック終了まで出ず、bail 前の出力が消える | `tests/redundancy/stdout_before_bail.mtn`<br>`examples/llm/pending/stdout_before_bail.mtn` | `a` が出る | 毎回出力なし | する |
| 14 | 整数オーバーフローが黙ってラップ | `tests/functional/basic/int_overflow_fail_fast.mtn` | `overflow` | 毎回 `-9223372036854775808` | する |
| 15 | ループ上限が固定値（100 万、ブロック内 10 万） | `tests/functional/basic/loop_no_fixed_limit.mtn`<br>`tests/load/long_loop_10m.mtn`<br>`tests/functional/basic/nested_loop_no_fixed_limit.mtn` | 完走 | 毎回 `exceeded maximum iteration limit (1000000)`<br>同上<br>#3 が先に出て `undefined variable 's'` | する（3 本目は #3 を直すと #15 の検証になる） |

## D. 言語機能の未実装

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 16 | バウンダリーを値として関数の引数に渡せない（ADR-012） | ★`tests/functional/basic/boundary_as_func_arg.mtn`<br>`examples/llm/pending/option_boundary_argument.mtn`（契約付き） | 9000 | 毎回 `undefined variable 'opt'` | する |
| 17 | `obj.xs:push(v)` でバウンダリー内の配列に追加できない | ★`tests/functional/basic/boundary_array_push.mtn` | 2 | 毎回 `':push' target 'o.xs' is not an array` | する |
| 18 | `import ... as`、`import "path"`、`use ... as` が構文エラー | ★`tests/syntax/import_alias_ok.mtn`<br>★`tests/syntax/import_path_ok.mtn`<br>★`tests/syntax/use_alias_ok.mtn`<br>`examples/llm/pending/import_alias.mtn` | parse 成功 | `expected ';', found 'as'`<br>`expected identifier, found '"./std/muton/str.mtn"'`<br>`expected ';', found 'muton'` | する |

補足: 「foreach の対象にバウンダリーを渡すと `undefined variable`」は、仕様上 foreach は配列と `stdin:lines` だけが対象（`docs/llm/good-vs-bad.md` 4.2）なので障害ではありません。#16 は関数引数に絞っています。

## E. 性能・構造（障害の手前）

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 19 | トップレベル変数が一つの境界に乗り、別々の変数を書くブロックでも逐次になる | ★`tests/performance/toplevel_vars_parallel.mtn`（比較基準 ★`boundary_vars_parallel.mtn`） | 基準と同程度の時間 | 0.145 秒。基準（別バウンダリー）は 0.077 秒、1 ブロックだけなら 0.074 秒で、ちょうど 2 倍 | する（出力は正しいので時間を比べて判定） |
| 20 | 2,000 ブロックで遅い（全量クローン、1 ブロック 1 OS スレッド、単一 Mutex） | `tests/load/many_blocks_2000.mtn` | 5 秒以内 | 30.2 秒 | する |
| 21 | 「warding された変数に触れるブロックは逐次実行」の規則が未実装。`docs/mutonse.md` 4.1 は逆の記述（Read はロックしない） | ★`tests/concept/seq_equiv_raw.mtn`（書き→読み）<br>#1、#2 のスクリプトも同じ規則の違反 | `23` | `23` が 15 回、`33` が 15 回 | する（非決定）。仕様書の修正も必要 |

## 一覧に無かった障害

| # | 障害 | 再現スクリプト | 期待 | master での結果 | 再現 |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 22 | 未定義関数のエラーに AST の Debug 表現が出る | `tests/concept/failfast_undefined_function_message.mtn` | `nosuch` と行番号を含み `Expr {` を含まない | `undefined function 'Expr { kind: Ident("nosuch"), span: ...` | する |

## 再確認の手順

```sh
cargo build --release -p muton-cli
tests/run.sh -n 20 concept functional/concurrency functional/basic   # 非決定的な #2 #5 #6 #21
tests/run.sh functional/error_handling syntax redundancy
tests/run.sh -n 1 performance load
```

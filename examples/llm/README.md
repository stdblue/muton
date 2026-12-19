# examples/llm — LLM 向けの慣用サンプル集

LLM（と人間）が「まとんは普通こう書く」を学ぶためのサンプルです。言語の要点は [llms.txt](../../llms.txt)、書き間違えやすい箇所は [docs/llm/good-vs-bad.md](../../docs/llm/good-vs-bad.md) にまとめています。

- 各 `.mtn` は仕様（docs/muton-script.md、docs/mutonse.md、ADR-010〜016）どおりの正しい書き方だけで書いています。廃止構文や、わざとエラーにするコードは入れていません。
- 冒頭のコメントに、そのサンプルの要点と v0.1.3 での動作を書いています。
- `.out` は期待する標準出力、`.in` は標準入力です。直下の 12 件は v0.1.3 で期待どおりに動きます（20 回連続実行で確認）。

| ファイル | 内容 |
| :--- | :--- |
| [01_hello.mtn](01_hello.mtn) | 出力の基本（`<<`、`endl`、`stderr`） |
| [02_values_and_types.mtn](02_values_and_types.mtn) | 5 つの型、初期化必須、型制約と明示型変換、数値昇格 |
| [03_branching.mtn](03_branching.mtn) | if / else if / else、switch（複数ラベル・const パス） |
| [04_loops.mtn](04_loops.mtn) | for / while / do-while / loop・define・condition / foreach |
| [05_functions_and_pipeline.mtn](05_functions_and_pipeline.mtn) | func、型注釈、固定長引数、`>>` パイプライン |
| [06_boundaries.mtn](06_boundaries.mtn) | バウンダリー＝名前空間＝辞書、メッセージ送信、func&lt;T&gt;、参照不在 |
| [07_contracts.mtn](07_contracts.mtn) | contract、契約違反の拒否、Streamable |
| [08_parallel_blocks.mtn](08_parallel_blocks.mtn) | `{ }` ブロックの自動並列、warding / unwarded / strict 変数 |
| [09_error_recovery.mtn](09_error_recovery.mtn) | try / retry / recover / bail、err、const の定数表 |
| [10_text_processing.mtn](10_text_processing.mtn) | stdin の行処理、muton.str、正規表現 |
| [11_json_fs_time_env.mtn](11_json_fs_time_env.mtn) | JSON と NULL、ファイル、時刻、環境変数、数学 |
| [12_const_and_serialize.mtn](12_const_and_serialize.mtn) | const、serialize / restore |

## pending/ — 仕様どおりだが v0.1.3 では動かない書き方

[pending/](pending/) には、仕様上は正しいが v0.1.3 の既知不具合で期待どおりに動かないものを分けています。各ファイルの冒頭に、仕様上の結果・v0.1.3 での実際の動き・回避策を書いています。`.out` は仕様どおりの期待出力なので、不具合が直れば通るようになります。

| ファイル | 不具合 |
| :--- | :--- |
| [loop_in_block.mtn](pending/loop_in_block.mtn) | ブロック内のループから外側変数を参照すると undefined variable |
| [func_effect_in_blocks.mtn](pending/func_effect_in_blocks.mtn) | 並列ブロックから呼んだ func の書き込みが消える |
| [read_then_write_order.mtn](pending/read_then_write_order.mtn) | 読み→書き（WAR）の順序が守られない |
| [push_in_for_loop.mtn](pending/push_in_for_loop.mtn) | for / while 内の `:push` が消える |
| [option_boundary_argument.mtn](pending/option_boundary_argument.mtn) | バウンダリーを関数の引数に渡せない |
| [freeze.mtn](pending/freeze.mtn) | `:freeze` 後の書き込みが通ることがある |
| [err_code_kinds.mtn](pending/err_code_kinds.mtn) | システムエラーの err.code が区別されない |
| [stdout_before_bail.mtn](pending/stdout_before_bail.mtn) | 停止前の stdout が消え、bail のコードが終了コードにならない |
| [import_alias.mtn](pending/import_alias.mtn) | `import ... as` が構文エラー |

## 実行

リポジトリ直下で実行します（`import muton.*` の検索パスが相対のため）。

```sh
cargo build --release -p muton-cli
scripts/check-llm-docs.sh                    # 対比集のコードブロックと直下のサンプルを検証
tests/run.sh -n 20 $(ls examples/llm/*.mtn)  # サンプルだけを 20 回ずつ
tests/run.sh -n 1 examples/llm/pending       # 不具合の修正状況を確認（v0.1.3 では全件 FAIL）
```

# examples/llm — LLM 向けの慣用サンプル集

LLM（と人間）が「まとんは普通こう書く」を学ぶためのサンプルです。言語の要点は [llms.txt](../../llms.txt)、書き間違えやすい箇所は [docs/llm/good-vs-bad.md](../../docs/llm/good-vs-bad.md) にまとめています。

- 各 `.mtn` は仕様（docs/muton-script.md、docs/mutonse.md、ADR-010〜016）どおりの正しい書き方だけで書いています。廃止構文や、わざとエラーにするコードは入れていません。
- 冒頭のコメントに、そのサンプルの要点を書いています。
- `.out` は期待する標準出力、`.in` は標準入力、`.exit` は期待する終了コードです。全件が v0.4.1 で期待どおりに動きます。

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
| [13_bytes_and_formats.mtn](13_bytes_and_formats.mtn) | byte / byte[]、圧縮、CSV / TOML / YAML、`muton.process:exit`（v0.4.1） |

1 つの要点だけを示す短いサンプルです。

| ファイル | 内容 |
| :--- | :--- |
| [loop_in_block.mtn](loop_in_block.mtn) | ブロックの中のループから外側の変数を更新する |
| [func_effect_in_blocks.mtn](func_effect_in_blocks.mtn) | 並列ブロックからメッセージで状態を更新する |
| [read_then_write_order.mtn](read_then_write_order.mtn) | 先に読むブロックと後で書くブロックの順序 |
| [push_in_for_loop.mtn](push_in_for_loop.mtn) | for の中で配列に `:push` する |
| [option_boundary_argument.mtn](option_boundary_argument.mtn) | オプション用バウンダリーを契約付きで関数に渡す |
| [freeze.mtn](freeze.mtn) | `:freeze` / `:unfreeze` |
| [err_code_kinds.mtn](err_code_kinds.mtn) | `err.code` で失敗の種類を見分ける |
| [stdout_before_bail.mtn](stdout_before_bail.mtn) | 停止する前の出力は残り、終了コードは 1 になる |
| [import_alias.mtn](import_alias.mtn) | `import ... as` |

## 実行

リポジトリ直下で実行します（`import muton.*` の検索パスが相対のため）。

```sh
cargo build --release -p muton-cli
scripts/check-llm-docs.sh                    # 対比集のコードブロックと直下のサンプルを検証
tests/run.sh -n 20 $(ls examples/llm/*.mtn)  # サンプルだけを 20 回ずつ
```

# tests — muton ゴールデンテスト

入力スクリプト（`.mtn`）と期待結果を対で置き、`tests/run.sh` で処理系の振る舞いを検証します。
期待値は「仕様どおりに動いた場合の正しい結果」です。各 `.mtn` 冒頭の `// 状態:` に v0.1.3（2da5678）時点の実測を記録しています。

## 分類

| ディレクトリ | 分類 | 検証内容 | v0.1.3 |
| :--- | :--- | :--- | :--- |
| `concept/` | コンセプト保証 | 自動並列でもスクリプト順の逐次実行と同じ結果になること、リファレンス不在（値コピー）、try/retry の完全ロールバック（外部 I/O は取り消さない。ADR-019）、Fail-Fast、const・freeze・contract による保護 | 16 PASS / 2 FAIL |
| `functional/basic/` | 機能試験：基本演算、ループ、呼出 | 演算と型変換、各ループ形式、switch、func・メッセージ・再帰、配列、serialize | 10 PASS / 6 FAIL |
| `functional/concurrency/` | 機能試験：スレッド管理、同時並行性 | ブロックの `[in]`/`[out]` 収集、warding/unwarded/strict 変数（ADR-018）、並列ブロック間の更新反映 | 10 PASS / 1 FAIL |
| `functional/io_stdlib/` | 機能試験：外部I/O、標準ライブラリ | stdin・stderr・fs・str・math・time・env・json・collection・Streamable | 17 PASS |
| `functional/error_handling/` | 機能試験：エラー処理、回復 | err の各フィールド、bail の 4 形式、関数境界を越える伝播、パイプライン recover | 9 PASS / 3 FAIL |
| `syntax/` | 構文試験 | 廃止・制限した構文が構文エラーになること、有効な書き方が通ること（`muton_cli parse` で判定） | 19 PASS / 6 FAIL |
| `performance/` | 性能試験 | 再帰・ループ・文字列連結・ブロック実行の速度。`.limit` は v0.1.3 実測の約 3 倍で、性能劣化（リグレッション）の検出用 | 6 PASS |
| `load/` | 負荷試験 | ブロック 2,000 個、独立バウンダリー 200 個、1,000 万回ループ、再帰 1 万段。`.limit` は達成目標 | 1 PASS / 3 FAIL |
| `redundancy/` | 冗長性試験 | 障害時に状態が壊れないこと、障害後の継続、プロセスを落とさないこと、永続化の往復 | 3 PASS / 2 FAIL |
| `regression/` | 回帰・互換性試験 | examples/ と仕様書のコード例、`//! muton:version` | 未着手 |
| `endurance/` | 長時間稼働（耐久）試験 | 常駐・REPL での資源の増加 | 未着手（専用ランナーが必要） |
| `security/` | セキュリティ試験 | トークン認証、公開レベル、リモート権限、プラグイン隔離 | 未着手（専用ランナーが必要） |
| `distributed/` | 分散・相互接続試験 | エンジン間接続、public shared 同期、HLC・ETag、gRPC プラグイン | 未着手（専用ランナーが必要） |

FAIL はすべて既知の不具合です（[v0.2.0 移行前レビュー](https://claude.ai/artifact/FMASyqQNNjhdxFAXdJ6b4C)）。障害ごとの再現スクリプトと master での再現結果は [KNOWN_ISSUES.md](KNOWN_ISSUES.md) にまとめています（master 63eabe4 で 111 件中 92 PASS / 19 FAIL。ADR-018 の strict 変数の試験 4 件を加えた 47421a2 時点で 114 件中 91 PASS / 23 FAIL。ADR-019 で #8 を仕様どおりに変えた後は 114 件中 92 PASS / 22 FAIL）。

未着手の分類は、各フォルダーの README.md に対象を記載しています。冗長性試験のうちメッシュの死活監視・フェイルオーバー・分断回復（v0.8.0）は、`distributed/` 用ランナーで扱います。

## 実行

リポジトリ直下で実行します（`import muton.*` の検索パスが相対のため）。

```sh
cargo build --release -p muton-cli
tests/run.sh concept functional syntax redundancy   # 各 3 回
tests/run.sh -n 20 concept functional/concurrency   # 非決定的な不具合はこちらで検出
tests/run.sh -n 1 performance load           # 時間がかかるため 1 回
```

N 回のうち 1 回でも期待と違えば FAIL です。たとえば `concept/seq_equiv_war` は 1 回だけだと偶然 PASS することがあります。

## CI（GitHub Actions）

`.github/workflows/ci.yml` が push（master・develop）と PR のたびに次を実行します。

| ジョブ | 内容 | 失敗時 |
| :--- | :--- | :--- |
| `cargo test` | `cargo test --workspace --locked`（Windows プラグインも Linux でビルド・テスト可能） | CI 失敗 |
| ゴールデンテスト | `concept functional syntax redundancy` を各 3 回、`concept functional/concurrency` を各 20 回 | CI 失敗 |
| 性能・負荷試験 | `performance load` を各 1 回 | 参考扱い（CI は通す） |

ゴールデンテストは既知の FAIL を含むため、`tests/ci-check.sh` が結果を [expected-failures.txt](expected-failures.txt) と照合して判定します。

- 一覧に無いテストが FAIL した → **新しい FAIL**（悪化）
- 一覧にあるテストが PASS した → **既知 FAIL の解消**。一覧から行を消し、KNOWN_ISSUES.md を更新する
- 一覧にあるファイルが存在しない → 一覧が古い

いずれも CI 失敗になり、ジョブの Summary に内訳が出ます。手元でも同じ判定ができます。

```sh
tests/ci-check.sh -n 3 concept functional syntax redundancy
```

性能・負荷試験は CI ランナーの実行時間のぶれが大きく、`.limit`（性能は手元実測の約 3 倍、負荷は達成目標）で誤判定しうるため、結果は Summary で確認する参考扱いです。

## ファイル規約

- `<名前>.mtn` — テスト本体（冒頭に目的と状態のコメント）
- `<名前>.out` — 期待する標準出力（完全一致）
- `<名前>.exit` — 期待する終了コード（省略時 0。`.stderr` があるテストは `.exit` がなければ検査しない）
- `<名前>.stderr` — 標準エラーに含まれるべき文字列を 1 行ずつ。行頭 `!` は含まれてはならない文字列
- `<名前>.limit` — 実行時間の上限（秒）
- `<名前>.in` — 標準入力に流す内容（省略時は空）
- `syntax/` 配下は構文解析のみ（`muton_cli parse`）で、`.exit` と `.stderr` を検査
- テストが書き出す一時ファイルは `target/muton-tests-*` とし、ランナーが毎回削除します

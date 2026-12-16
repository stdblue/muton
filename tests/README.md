# tests — muton ゴールデンテスト

入力スクリプト（`.mtn`）と期待結果を対で置き、`tests/run.sh` で処理系の振る舞いを検証します。
期待値は「仕様どおりに動いた場合の正しい結果」です。各 `.mtn` 冒頭の `// 状態:` に v0.1.3（2da5678）時点の実測を記録しています。

## 分類

| ディレクトリ | 分類 | 検証内容 | v0.1.3 |
| :--- | :--- | :--- | :--- |
| `concept/` | コンセプト保証 | 自動並列でもスクリプト順の逐次実行と同じ結果になること、リファレンス不在（値コピー）、try/retry の完全ロールバック、Fail-Fast、const・freeze・contract による保護 | 10 PASS / 7 FAIL |
| `functional/basic/` | 機能試験：基本演算、ループ、呼出 | 演算と型変換、各ループ形式、switch、func・メッセージ・再帰、配列、serialize | 9 PASS / 5 FAIL |
| `functional/concurrency/` | 機能試験：スレッド管理、同時並行性 | ブロックの `[in]`/`[out]` 収集、warding/unwarded/strict、並列ブロック間の更新反映 | 5 PASS / 6 FAIL |
| `performance/` | 性能試験 | 再帰・ループ・文字列連結・ブロック実行の速度。`.limit` は v0.1.3 実測の約 3 倍で、性能劣化（リグレッション）の検出用 | 4 PASS |
| `load/` | 負荷試験 | ブロック 2,000 個、独立バウンダリー 200 個、1,000 万回ループ、再帰 1 万段。`.limit` は達成目標 | 0 PASS / 4 FAIL |
| `redundancy/` | 冗長性試験 | 障害時に状態が壊れないこと、障害後の継続、プロセスを落とさないこと、永続化の往復 | 2 PASS / 3 FAIL |

FAIL はすべて既知の不具合です（[v0.2.0 移行前レビュー](https://claude.ai/artifact/FMASyqQNNjhdxFAXdJ6b4C)）。

冗長性試験のうち、メッシュの死活監視・フェイルオーバー・分断回復（v0.8.0）は複数プロセスの起動が必要なため、現ランナーの対象外です。対応時に別ランナーを追加します。

## 実行

リポジトリ直下で実行します（`import muton.*` の検索パスが相対のため）。

```sh
cargo build --release -p muton-cli
tests/run.sh concept functional redundancy   # 各 3 回
tests/run.sh -n 20 concept functional/concurrency   # 非決定的な不具合はこちらで検出
tests/run.sh -n 1 performance load           # 時間がかかるため 1 回
```

N 回のうち 1 回でも期待と違えば FAIL です。たとえば `concept/seq_equiv_war` は 1 回だけだと偶然 PASS することがあります。

## ファイル規約

- `<名前>.mtn` — テスト本体（冒頭に目的と状態のコメント）
- `<名前>.out` — 期待する標準出力（完全一致）
- `<名前>.exit` — 期待する終了コード（省略時 0。`.stderr` があるテストは `.exit` がなければ検査しない）
- `<名前>.stderr` — 標準エラーに含まれるべき文字列を 1 行ずつ。行頭 `!` は含まれてはならない文字列
- `<名前>.limit` — 実行時間の上限（秒）
- テストが書き出す一時ファイルは `target/muton-tests-*` とし、ランナーが毎回削除します

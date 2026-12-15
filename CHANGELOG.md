# Changelog

> [!WARNING]
> **ver. 0.x 系は破壊的な変更を含みます。** 安定版（v1.0.0）到達までは仕様・API が変更される可能性があるため、常に最新バージョンをご利用ください。

## v0.1.2 — 構文・演算子優先順位・型変換メッセージ（`:type`）の刷新と厳格化

### 破壊的変更（Breaking Changes）
- スペルミス修正のため、L5 組み込みメッセージおよび `muton.freezable`（`Freezable` 契約）の `:is_freezed` を `:is_frozen` へリネームし、旧 `:is_freezed` を削除 (#8)。
- メモリバウンダリーおよびブロックのロック修飾子を `warding` / `unwarded` に統一し、`object`（バウンダリー宣言・型キーワード両方）・`module`・旧 `ward` キーワードを廃止 (#9)。
- スクリプトおよび第 0 層ライブラリのファイル拡張子を `.mtn` に統一し、`.muton` 拡張子の `import` 探索を廃止 (#10)。
- 数値型表記を整数型 `integer`・浮動小数点型 `float` に統一し、旧 `real` 型キーワードおよびキャスト先・契約型チェックの `"real"` を廃止 (#11)。
- 冗長な `const var` 宣言を廃止し、`const` 単体による定数宣言（`const X = 10;` / `public const X = 10;`）へ統一 (#12)。
- 独自のダッシュコメント `/-- ... --/` を廃止し、`//` および `/* ... */` に統一 (#13)。
- **ストリーム（`<<`）・パイプライン（`>>`）・ビットシフト（`<<<` / `>>>`）の分離と優先順位再編成（ADR-007）**:
  - 整数ビットシフトを 3 文字演算子 `<<<` / `>>>`（複合代入 `<<<=` / `>>>=`）へ分離し、`<<` をストリーム出力専用、`>>` を順方向パイプライン専用へ独立配置（`assign_expr` < `stream_expr` (`<<`) < 論理・比較 < `pipe_expr` (`>>`) < `shift_expr` (`<<<`/`>>>`) < 四則演算）。整数に対する `<<` / `>>` の誤用は Fail-Fast 化。
  - パイプライン `>>` を常に第 1 引数自動挿入（thread-first）へ統一し、レシーバなしメッセージ（`val >> :integer` 等）を追加。`muton.str` および `muton.time:add_*` の引数順を thread-first に統一。
  - `Streamable` への `val >> stream` は戻り値に関わらず入力値 `val` を素通し（tee/tap）するよう統一。
- **`out <<` の廃止と `return` への統一（ADR-007）**:
  - `func` およびパイプライン `recover` ブロックからの返却をすべて `return expr;` に統一し、`out <<` を廃止。関数およびパイプライン `recover` ブロック外での `return` は構文エラー化。
- **C 風前置キャスト廃止・暗黙変換禁止・型変換メッセージ（`:type`）への統一（ADR-008）**:
  - `(integer)x` / `(string)v` 等の C 風前置キャストを廃止し、`target:integer` / `target:string` / `val >> :integer` へ統一（オブジェクト内 `func string` 等による L1 オーバーライド → L5 プリミティブ解決に対応）。
  - 変数宣言・再代入・関数引数・契約の `:T` における暗黙の型変換を禁止（Fail-Fast）。
  - 文字列からの `:integer` / `:float` で暗黙トリムを廃止、`:bool` は `"true"` / `"false"` の厳密パースのみ許可、小数部を含む `float` → `:integer`（例: `3.9:integer`）は情報欠落防止のため Fail-Fast 化。
  - 条件式および論理演算（`if` / `while` / `for` / `condition` / `!` / `&&` / `||`）を `bool` 型のみ厳格化（非 `bool` の truthy 変換は Fail-Fast）。
- **統合共有名前空間のキーワード統一**: `public share` を形容詞修飾子として一貫した **`public shared`** へ統一。

### 言語・評価系の改善・拡張
- **2 進数リテラル**: `0b` / `0B`（アンダースコア区切り対応、例: `0b1010`, `0B_1111_0000`）を追加。
- **`&&` / `||` の短絡評価**: 左辺で結果が確定した場合は右辺を評価しない標準仕様へ修正。
- **数値昇格比較の統一**: 四則演算に加え `==` / `!=` / `<` / `<=` / `>` / `>=` / `switch` で `integer` と `float` の数値昇格比較（`1 == 1.0` および `1 < 1.5` がともに `true`）を統一。
- **末尾カンマと lvalue 制約**: 配列・引数リスト・関数パラメータの末尾カンマを許容し、代入左辺および `++` / `--` の対象をパース段階で lvalue（識別子・メンバー・インデックス）に限定。
- **設計ドキュメント・サンプル**: ADR-007 / ADR-008 / ADR-009（`public shared` Steward モデル＋Rendezvous Hashing 提案）、`muton.math` ビット論理演算拡張計画、および [examples/stream_and_pipeline.mtn](examples/stream_and_pipeline.mtn) を追加。

## v0.1.1 — バウンダリ `:uml`/`:ir`・認証/ランタイム領域分離・グレースフル終了・プロファイル・イベントログ

### 言語・REPL メッセージ統一 (#1)
- `:uml` / `:ir` をバウンダリに対する L5 ビルトインメッセージとして実装（`app:uml;`、`app:uml("object", "plantuml");`、`app:ir;`、`mutonse:ir;`、`<engine_id>:ir;` に対応）。`object` 図は対象バウンダリの実行時 Object Graph から生成。
- `Engine::execute_admin_command` の未知コマンドを `mutonse` バウンダリへのメッセージ実行へフォールバックさせ、ローカル／リモート REPL のコマンドディスパッチを一本化。

### 実行時ユーザー権限・認証基盤（ADR-006 Phase 1）とユーザー別領域分離 (#3)
- `Engine` に起動オーナー（`Principal` / `Role`）および OS CSPRNG 生成の 256-bit 管理 Bearer トークンを保持。
- ユーザー別データ領域（Windows: `%LOCALAPPDATA%\muton\`、Unix: `$HOME/.muton/` `0700`/`0600`）に `run/<id>.token`、`state/<id>.bin`、`profiles/<name>.conf`、`logs/<id>.log` を分離し、複数エンジン起動時の状態ファイル衝突を解消。
- `ExecCommand` / `ExecSnippet` に gRPC メタデータ `authorization: Bearer <token>` 検証を必須化（`RemoteClient` はローカルのトークンファイルを自動読込、`--token` / `MUTON_ADMIN_TOKEN` 指定も可）。
- パーマネント時のシリアライズ先設定（`--state-dir` / `state_dir` / `MUTON_STATE_DIR` / ユーザー別 `<engine_id>.bin`）を追加。

### グレースフル終了・ピア同期・オーナー離脱 (#2)
- `Engine::graceful_shutdown` と `MutonseMesh::LeavePeer` RPC を実装。終了時に `public share` の最新状態を接続中ピアへ `await` フラッシュし、オーナーサービスの `unregister` と離脱通知（相手側からの `mutonse.<peer_id>.*` マウント削除）を行ったうえで状態保存・トークン削除を実行。
- `muton_se` の gRPC リスナーを `serve_with_incoming_shutdown` 化し、`:shutdown` レスポンス返却後に安全にドレイン停止。
- REPL コマンド `:shutdown` および `muton_cli stop [--profile <name>] [<ID>... | --all]` を追加。

### デフォルトプロファイル一本化と `muton_cli` ライフサイクル制御 (#4)
- `--config` を廃止して `--profile <name>`（標準: `default`）に一本化。初回起動時に固有 `engine_id`（`e_xxxx`）を発行し `permanent = false` でプロファイルを自動作成（ワンショット実行で未指定時は作成しない）。
- `muton_cli` が非 `permanent` で起動した `muton_se` は `:quit` / EOF 時に自動でグレースフル終了（`:detach` や `--permanent` で常駐維持可）。
- `muton_cli profiles` を追加し、`muton_cli ps` に `(profile: <name>)` を併記。

### イベントログ・`verbose` / `log_level` 設定 (#5)
- ゼロ依存の構造化イベントロガー（`EventLogger`）を追加し、ライフサイクル・認証失敗/成功・メッシュ連携・管理コマンドをリングバッファ（512 件）および `<user_data_dir>/logs/<engine_id>.log` に記録。
- `muton_se` に `-v` / `--verbose`、`-vv`、`-q` / `--quiet`、`--log-level`、`--log-file` を追加（プロファイルおよび `MUTON_LOG_LEVEL` 対応）。
- REPL コマンド `:logs [N]` および `muton_cli logs [--profile <name>] [-n <count>] [<ID>]`（停止時はローカルログファイルへ自動フォールバック）を追加。

## v0.1.0 — 基本機能セット公開リリース

### 言語・コンパイラ (`muton-lang`)
- ファイルヘッダディレクティブ：`//! muton:version`（バージョン互換検証）、`//! muton:encoding`（`utf-8` / `ascii` / `latin1` デコード）、`//! muton:boundary`（ファイルメモリバウンダリー名指定）
- コア構文：`var`＋任意型ヒント、`const`（解除不可）、数値アンダースコア区切り、`ward`（境界ロック）vs `object`（変数単位ロック）
- 可視性・分散宣言：`private` / `protected` / `public` / `public share`（統合共有名前空間）
- メッセージング・契約：モジュール内 `func`＋独立 `func<T : Contract>` の 2 段階解決、`out <<`、`>>` パイプライン
- 制御構文：`loop` 修飾子＋`while` / `for` / `foreach` / `do-while` / `if` / `switch`（ネスト対応）
- トランザクショナル動的エラー回復：`throw` なしの `try` / `retry(N)` / `>> recover`
- ブロック IR 変換・Promise DAG 構築・UML 自動生成（Object / Sequence / DAG、Mermaid / PlantUML）

### 実行環境・分散メッシュ (`mutonse`)
- Object Graph（Undo / Redo / `commit` / `transact` / `rollback`）および起動時復元・終了時自動保存（Protobuf スナップショット）
- 階層的ロックマネージャ（`warding` / `strict` / `unwarded`）とマルチスレッド Promise DAG スケジューラ
- 統一分散メッシュ：gRPC `MutonseMesh` / `MutonPlugin` 分離、HLC (`u64`) LWW 新旧判定、64bit ETag CAS 競合検知、削除・凍結同期、サービス登録・離脱ゴシップ、切断クリーンアップ
- Wasm プラグイン（`wasmi` + Protobuf ABI / 直接数値呼び出し）
- LLVM JIT バックエンド（`--features llvm-jit` / `inkwell`）

### 標準ライブラリ・プラグイン・CLI
- 第 0 層 `.mtn` 契約ライブラリ：`muton.collection`、`muton.serializable`、`muton.freezable`、`muton.json`
- 第 3 層 Rust 高速ライブラリ：`muton.stdio`、`muton.fs`、`muton.str`（SIMD・キャッシュ正規表現）、`muton.math`（初等関数・統計・ベクトル）、`muton.time`（UTC カレンダー・ISO-8601）、`muton.env`（Dict 互換）
- 外部プラグイン：`muton-plugin-curl`（gRPC HTTP クライアント）、`muton-plugin-mcp`（MCP JSON-RPC 2.0 サーバー）
- CLI / REPL (`muton-cli`)：`repl` / `run` / `parse` / `ir` / `uml`

# Changelog

> [!WARNING]
> **ver. 0.x 系は破壊的な変更を含みます。** 安定版（v1.0.0）到達までは仕様・API が変更される可能性があるため、常に最新バージョンをご利用ください。

## Unreleased

### 破壊的変更（Breaking Changes）
- スペルミス修正のため、L5 組み込みメッセージおよび `muton.freezable`（`Freezable` 契約）の `:is_freezed` を `:is_frozen` へリネームし、旧 `:is_freezed` を削除 (#8)。
- メモリバウンダリーおよびブロックのロック修飾子を `warding` / `unwarded` に統一し、`object`（バウンダリー宣言・型キーワード両方）・`module`・旧 `ward` キーワードを廃止 (#9)。
- スクリプトおよび第 0 層ライブラリのファイル拡張子を `.mtn` に統一し、`.muton` 拡張子の `import` 探索を廃止 (#10)。
- 数値型表記を整数型 `integer`・浮動小数点型 `float` に統一し、旧 `real` 型キーワードおよびキャスト先・契約型チェックの `"real"` を廃止 (#11)。
- 冗長な `const var` 宣言を廃止し、`const` 単体による定数宣言（`const X = 10;` / `public const X = 10;`）へ統一 (#12)。
- 独自のダッシュコメント `/-- ... --/` を廃止し、`//` および `/* ... */` に統一 (#13)。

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

# Changelog

> [!WARNING]
> **ver. 0.x 系は破壊的な変更を含みます。** 安定版（v1.0.0）到達までは仕様・API が変更される可能性があるため、常に最新バージョンをご利用ください。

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

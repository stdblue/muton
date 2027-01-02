# muton 拡張アーキテクチャ仕様 (`docs/extensions.md`)

`muton` の拡張機構は、スクリプト側からはすべて統一的なメッセージング構文 **`<namespace>:<func>(args...)`** および **`>>` パイプライン** で呼び出し、裏側を 4 層で使い分けます。

---

## 1. 4 層構成と推奨ライン

| 層 | 種別 | 主な用途 | 推奨度 |
| :--- | :--- | :--- | :--- |
| **第 0 層** | **`.mtn` ライブラリ** | `contract` / `func<T>` / `warding` / `unwarded`（例: `collection.mtn`, `serializable.mtn`, `freezable.mtn`, `json.mtn`） | ⭐⭐⭐ 標準 |
| **第 1 層** | **Wasm プラグイン（`wasmi`）** | 計算・パース・変換などポータブルな基本拡張 | ⭐⭐⭐ 基本拡張の主軸 |
| **第 2 層** | **gRPC プラグイン（サービスメッシュ）** | HTTP / DB / 他言語連携などサードパーティ拡張 | ⭐⭐⭐ 外部・OS 資源連携 |
| **第 3 層** | **Rust 組み込み（`NativeRegistry`）** | `muton.stdio` / `muton.fs` / `muton.str` / `muton.math` / `muton.time` / `muton.env` / `muton.memmap` | ⭐⭐ 基盤・超低レイテンシ |
| *(番外)* | C-ABI FFI (`.dll`/`.so`) | — | ❌ 当面非推奨（クラッシュで本体停止） |

---

## 2. 統一 `import` 解決順序

`import a.b;` を実行すると、`mutonse` は以下の順序で自動解決します：

1. **`.mtn` ファイル**: 検索パス（実行ファイル親ディレクトリ → `.` → `std/` → `MUTON_PATH`）上の `a/b.mtn`, `a/b/mod.mtn`
2. **`.wasm` プラグイン**: 検索パス上の `a/b.wasm`（自動的に `a.b` 名前空間へ Wasm プラグインとしてマウント）
3. **gRPC サービスメッシュ**: サービスメッシュレジストリに `a.b` が登録されていればエンドポイントを自動発見して gRPC プラグインとしてマウント
4. **組み込みネイティブ仮想空間**: `muton.io.console`, `muton.stdio`, `muton.fs` 等

---

## 3. Wasm / gRPC 共通 Protobuf ABI

Wasm プラグインと gRPC プラグインは、**同一の Protobuf メッセージ（`mutonse.v1.CallMessageRequest` / `CallMessageResponse` / `ValueProto`）** を使用します。

### Wasm Protobuf ABI（文字列・配列・全 `Value` 型対応）
Wasm モジュールが以下をエクスポートしている場合、Protobuf ABI で呼び出されます：
- `memory`: 線形メモリ
- `muton_alloc(size: i32) -> i32`: リクエスト書き込み用バッファを確保してポインタを返す
- `muton_call(req_ptr: i32, req_len: i32) -> i64`: `CallMessageRequest` の Protobuf バイト列を受け取り、`CallMessageResponse` の Protobuf バイト列を線形メモリへ書き込んで `(resp_ptr << 32) | resp_len` の `i64` を返す

### `byte` と `byte[]`（`v0.4.1`、[ADR-028](design-decisions.md)）
`ValueProto` に `bytes_val = 7`（`byte[]`）と `byte_val = 8`（`byte`）が加わりました。

- `v0.4.0` までの `mutonse.proto` で作ったプラグインは、これらを値なしとして読みます。`byte` / `byte[]` を受け取るプラグインは、新しい `mutonse.proto` で作り直してください。使わないプラグインは、そのままで動きます。
- 返す `ValueProto` の `kind` は空にできません。空か未知の種類を受け取ると、`mutonse` はエラーにします。値が無いときは `null_val` を入れます。
- 別の `mutonse` との間では、相手が `v0.4.1` より古いと分かったら送りません。要求のメタデータ `muton-reads-bytes` が、読めることの印です。
- Rust の `mutonse::mesh::proto_to_value` は `Result` を返します。

### Wasm 直接数値呼び出し（軽量互換モード）
`muton_call` を持たない単純な Wasm モジュール（例: `(export "add") (param i64 i64) (result i64)`）も、数値型引数・戻り値でそのまま直接呼び出せます。

---

## 4. gRPC サービスメッシュ（`MutonPlugin` 最小インターフェース＆ネットワーク共有）

- **プロトコル分離（`MutonPlugin` vs `MutonseMesh`）**: サードパーティ gRPC プラグイン（例: `muton-plugin-curl`）は単一 RPC（`mutonse.v1.MutonPlugin/CallMessage`）だけを実装すれば動作する（`mutonse` 本体は同一ポート上でエンジン間同期用の `MutonseMesh` と `MutonPlugin` の両方を公開）。
- プラグインは起動時にサービス名（例: `ext.curl`）と gRPC エンドポイントをサービスメッシュへ登録する。
- REPL の `:register <service_name> <http://host:port>` / `:unregister <service_name>`（または API の `register_mesh_service` / `unregister_mesh_service`）で登録・離脱でき、接続済みの全 `mutonse` ノードへネットワーク越しに自動共有・削除伝搬される：
  - **接続時の初期同期**: `HandshakeResponse.services` により既存カタログを一括取得
  - **接続後のライブ伝搬**: `JoinMesh` ストリーム（`MeshEvent.service`）および双方向の `AnnounceService` RPC により、後から追加されたサービスもリアルタイムにゴシップ伝搬
- どの `mutonse` ノード上でも `import <service_name>;`（または `:services` で一覧確認）するだけで、ローカル・リモートを意識せず透過的に `<service_name>:<func>(args...)` を呼び出せる。
- プロセスが分離されているため、プラグイン側のタイムアウトや異常終了時にも `mutonse` 本体は安全に動作を継続できる（「よく止まる、すぐ直る」）。
- 呼び出しは、プラグインが生きている間は待ち続ける。`mutonse` は待つ間、10 秒ごとに `grpc.health.v1.Health/Check` を呼び、20 秒応答がなければ `net.response_lost` とする。プラグインがこのサービスを実装する必要はない（`UNIMPLEMENTED` の応答で足りる）。
  - 長い処理は、通信用のスレッドを占有しないように書く（Rust / tokio なら `tokio::task::spawn_blocking`）。占有して生存確認に答えられないと、正常でも切断と判定される。
- 環境変数 `MUTON_CALL_TIMEOUT_MS`（ミリ秒、未設定と `0` は上限なし）で、1 回の呼び出しの合計時間に上限を付けられる。スクリプトから呼び出しごとに指定するには `muton.net:within(ms, f)` を使う（[ADR-024](design-decisions.md)）。超過は `net.timeout`。`net.timeout` と `net.response_lost` は、相手側が処理を終えた可能性がある「結果不明」（[ADR-023](design-decisions.md)）。

---

## 5. メッセージ解決の優先順位（包含階層 L1 → L5 ＋ 明示修飾）

短縮呼び出し `<target>:<selector>(args...)` のディスパッチ順序（**`public shared` や結合メッシュへの暗黙ネットワーク探索は行わない**）：
1. **L1（対象固有）**: `target` のモジュール内 `func` / 固有 Rust ネイティブ / 固有 Wasm プラグイン / 固有 gRPC プラグイン・リモート所有オブジェクト
2. **L2 / L3（現在スクリプト）**: 現在のスクリプト／REPL 境界内の独立 `func<T>`
3. **L4（`import` ライブラリ）**: `import` 済みの独立 `func<T>`（複数ライブラリで同名衝突した場合は **`AmbiguousMessage` で即停止**）
4. **L5（共通プリミティブ）**: `:ls`, `:count`, `:keys`, `:delete`, `:serialize`, `:restore`, `:freeze`, `:unfreeze`, `:is_frozen`, `:read_line`, `mutonse:id`

明示修飾 `<target>:<namespace>.<selector>(args...)` を書くと、上記探索をバイパスして `<namespace>` 上の定義を直接呼び出します。

---

## 6. MCP Server プラグイン（`muton-plugin-mcp`）

`crates/muton-plugin-mcp` は、Model Context Protocol（MCP JSON-RPC 2.0 over stdio）を話すスタンドアロン・プラグインであり、gRPC（`mutonse.proto`）越しに任意の `mutonse` へ接続して AI エージェントへ以下の機能を提供します：

- **起動方法**:
  - 既存の公開 `mutonse` へ接続: `muton-plugin-mcp --connect http://127.0.0.1:50051`（または `--connect mutonse.<id>`）
  - 単体起動（内蔵 `mutonse` を自動起動）: `muton-plugin-mcp`
  - 接続先の管理トークン（`v0.4.1`）: `muton_eval` や `muton_undo` などの実行に必要。同じマシンの同じユーザーが起動した `mutonse` なら自動で読み込む。それ以外は `--token <token>` か `MUTON_ADMIN_TOKEN` で渡す。
- **公開 Tools**:
  - `muton_eval` / `muton_call_message` / `muton_list_objects` / `muton_get_object` / `muton_put_object`
  - `muton_undo` / `muton_redo` / `muton_commit`（AI の試行錯誤を Object Graph で即座に巻き戻し可能）
  - `muton_uml`（Mermaid UML 生成） / `muton_list_services`
- **公開 Resources**:
  - `muton://objects`（公開オブジェクトのスナップショット）
  - `muton://services`（サービスメッシュ上のサービス一覧）

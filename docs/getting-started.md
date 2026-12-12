# muton 入門ガイド (`docs/getting-started.md`)

`muton` のビルドから、対話環境（REPL）・スクリプト実行・UML 出力・永続化までの最初のステップをまとめます。

> [!WARNING]
> **ver. 0.x 系は破壊的な変更を含む場合があります。** 言語仕様・標準ライブラリ・実行環境ともに急速に進化しているため、常に最新バージョンをご利用ください。

---

## 1. ビルドと CLI コマンド体系

### 前提条件
- Rust（Edition 2024 対応ツールチェイン、`rustc` / `cargo`）
- （任意）LLVM JIT バックエンドを使う場合は [llvm-setup.md](llvm-setup.md) を参照

### ワークスペースのビルド・テスト

```powershell
cargo build --workspace
cargo test --workspace
```

### バイナリ構成と CLI サブコマンド一覧

`muton` は **サーバー（実行環境）** と **クライアント CLI** の 2 つの実行ファイルで構成されます：

| バイナリ | 役割 | 主な起動例 |
| :--- | :--- | :--- |
| **`muton_se`** | 実行環境（ワンショット実行、および `--permanent` による gRPC サーバー稼働・既定 `pipe://muton_se_<id>`） | `muton_se app.mtn` / `muton_se --permanent --load app.mtn` / `muton_se --config examples/muton_se.conf` |
| **`muton_cli`** | クライアント CLI / REPL（`ps` で稼働中 ID 一覧、`attach <ID>` で gRPC アタッチ） | `muton_cli ps` / `muton_cli attach main_server` / `muton_cli repl` |

#### `muton_se` オプション（実行時設定ファイル `--config` ＋ CLI 上書き）

| オプション | 説明 |
| :--- | :--- |
| `<file.mtn>` / `--load <file.mtn>` | 起動時に実行するスクリプト（位置引数は `--load` の省略形、複数回指定可）。`--permanent` なしなら実行後に終了 |
| `--permanent` | サーバーモードで起動し gRPC 待受（`--load` 併用時はスクリプト実行後にサーバー稼働、`Ctrl+C` で状態保存してグレースフル終了） |
| `--config <file>` | `key = value` 形式の実行時設定ファイルを読み込み（例: `examples/muton_se.conf`） |
| `--engine-id <id>` | エンジン ID を明示指定 |
| `--listen <endpoint>` | `--permanent` 時の gRPC 待受先（既定: `pipe://muton_se_<id>`。`pipe://...` / `\\.\pipe\...` / `unix://...` / `host:port` 対応） |
| `--mode <interp\|jit>` / `--jit` | 実行モード（既定: `interpreter`） |
| `--state <file>` / `--no-state` | ルート状態スナップショットの保存先指定／無効化 |
| `--search-path <dir>` | モジュール検索パスを追加（複数回指定可） |
| `--peer <url\|id>` | `--permanent` 起動時に接続する他 `muton_se` ピア（複数回指定可） |

#### `muton_cli` サブコマンド一覧

| コマンド | 説明 |
| :--- | :--- |
| `muton_cli`（引数なし） | 稼働中の `muton_se` へ対話的に接続（0 件なら新規起動を確認、1 件なら接続／新規起動を確認、複数なら選択） |
| `muton_cli ps` | ローカルで待ち受け中の `muton_se` パイプの ID 一覧を 1 行ずつ出力 |
| `muton_cli attach <ID \| pipe://... \| http://host:port>` | 稼働中の `muton_se` へ gRPC 接続し、リモート REPL を起動（`:detach` で切断） |
| `muton_cli repl [--attach <ID\|url>] [options]` | ローカル対話エンジンを起動（`--attach` 指定時はリモート接続） |
| `muton_cli run [--attach <ID\|url>] [options] <file \| -e source>` | `.muton` / `.mtn` スクリプトを実行（`--attach` 指定時はリモート実行） |
| `muton_cli parse <file \| -e source>` | パース結果（AST）を表示 |
| `muton_cli ir <file \| -e source>` | ブロック IR と Promise 依存 DAG を表示 |
| `muton_cli uml [--kind object\|sequence\|dag] [--format mermaid\|plantuml] <file \| -e source>` | コードから UML 図を生成 |

---

## 2. REPL の使い方

```powershell
# スタンドアロン起動
cargo run -p muton-cli --bin muton_cli -- repl

# 稼働中の muton_se ID を一覧し、ID 指定で gRPC アタッチ
cargo run -p muton-cli --bin muton_cli -- ps
cargo run -p muton-cli --bin muton_cli -- attach main_server
```

### 複数行入力と評価タイミング
- `;` で文が終わるか、ブロック `{ ... }` が閉じたタイミングで評価されます。
- 行途中で Enter を押すと `  ...> ` プロンプトで継続入力できます（`:cancel` でキャンセル）。

### 主な `mutonse` コマンド（`:<msg>` は `mutonse:<msg>` の省略形）

| コマンド | 動作 |
| :--- | :--- |
| `:ls` / `:objects` | 現在の Object Graph 上の全オブジェクトと可視性を表示 |
| `:graph` / `:history` | Undo / Redo 履歴ツリーを表示 |
| `:undo` / `:redo` | 1 バージョン戻る／進む |
| `:transact` / `:rollback` | トランザクション・セーブポイントの開始／巻き戻し |
| `:commit` | 現在状態を確定し、Undo バッファーを解放 |
| `:save [file]` / `:load [file]` | ルート状態を手動保存／復元 |
| `:ir` / `:uml [kind] [format]` | 直前に実行したスニペットの Block IR / UML を表示 |
| `:public [host:port]` | この `mutonse` を gRPC で外部公開 |
| `:connect <mutonse.id \| url>` | 別ノードへ接続（`:disconnect` で切断） |
| `:register <name> <url>` / `:services` | gRPC サービスメッシュへ登録／一覧表示（`:unregister` で解除） |
| `:wasm <ns> <file.wasm>` | Wasm プラグインをロード |
| `:quit` | 終了（終了時にルート状態を自動保存） |

---

## 3. 状態ファイルの永続化

`muton repl` および `muton run` は、デフォルトでカレントディレクトリの `.mutonse_state.bin`（Protobuf スナップショット）を起動時に復元し、終了時に自動保存します。

- **保存先を変更**: `--state path/to/state.bin`
- **一時実行などで永続化を無効化**: `--no-state`

```powershell
cargo run -p muton-cli -- run --no-state examples/hello.muton
```

---

## 4. 最初のスクリプトを書いて動かす

`hello.mtn`:

```muton
import muton.io.console;

stdout << "Hello, muton!" << endl;
```

実行と UML 確認：

```powershell
cargo run -p muton-cli -- run --no-state hello.mtn
cargo run -p muton-cli -- uml --kind sequence --format mermaid examples/counter_demo.muton
```

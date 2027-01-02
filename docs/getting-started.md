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
| **`muton_se`** | 実行環境（ワンショット実行、および `--permanent` による gRPC サーバー稼働・既定 `pipe://muton_se_<id>`） | `muton_se app.mtn` / `muton_se --permanent --profile default` / `muton_se --permanent --load app.mtn` |
| **`muton_cli`** | クライアント CLI / REPL（`ps` / `profiles` / `attach` / `stop` / `logs` / `repl` / `run`） | `muton_cli` / `muton_cli ps` / `muton_cli stop` / `muton_cli logs` |

#### `muton_se` オプション（起動プロファイル `--profile` ＋ CLI 上書き）

| オプション | 説明 |
| :--- | :--- |
| `<file.mtn>` / `--load <file.mtn>` | 起動時に実行するスクリプト（位置引数は `--load` の省略形、複数回指定可）。`--permanent` なしなら実行後に終了 |
| `--permanent` | サーバーモードで起動し gRPC 待受（`Ctrl+C`・`SIGTERM` または `:shutdown` / `muton_cli stop` で状態保存・ピア離脱してグレースフル終了） |
| `--profile <name>` | `<user_data_dir>/profiles/<name>.conf` を読み込み（未作成なら固有 `engine_id` で自動作成、`--permanent` 時の既定は `default`） |
| `--engine-id <id>` | エンジン ID を明示上書き |
| `--listen <endpoint>` | `--permanent` 時の gRPC 待受先（既定: `pipe://muton_se_<id>`。`pipe://...` / `\\.\pipe\...` / `unix://...` / `host:port` 対応） |
| `--mode <interp\|jit>` / `--jit` | 実行モード（既定: `interpreter`） |
| `--state <file>` / `--state-dir <dir>` / `--no-state` | ルート状態スナップショットの保存先指定／ディレクトリ指定／無効化（既定はユーザー別 `<user_data_dir>/state/<engine_id>.bin`） |
| `--search-path <dir>` | モジュール検索パスを追加（複数回指定可） |
| `--peer <url\|id>` | `--permanent` 起動時に接続する他 `muton_se` ピア（複数回指定可） |
| `-v` / `--verbose` / `-vv` / `-q` / `--log-level <lv>` / `--log-file <path\|none>` | イベントログのレベル・出力先を設定（既定: `info`、常駐時ログファイル `<user_data_dir>/logs/<engine_id>.log`） |

#### `muton_cli` サブコマンド一覧

| コマンド | 説明 |
| :--- | :--- |
| `muton_cli [--profile <name>] [--permanent] [-v]` | 対象プロファイル（既定 `default`）の `muton_se` へ接続（未稼働なら自動起動）。`--permanent` なし（かつプロファイル `permanent = false`）で起動した場合は `:quit` 時に自動でグレースフル終了 |
| `muton_cli ps` | ローカルで待ち受け中の `muton_se` の ID 一覧（プロファイル名があれば併記） |
| `muton_cli profiles` | 作成済みプロファイル一覧（`engine_id`・稼働状態・`permanent`/`ephemeral`）を表示 |
| `muton_cli attach [--token <token>] <ID \| endpoint>` | 稼働中の `muton_se` へ gRPC 接続し、リモート REPL を起動（ローカルのトークンファイルは自動読込） |
| `muton_cli stop [--profile <name>] [--token <token>] [<ID>... \| --all]` | 稼働中の `muton_se` をグレースフル終了（引数なしは `default` プロファイルを停止） |
| `muton_cli logs [--profile <name>] [-n <count>] [<ID>]` | エンジンの直近イベントログを表示（停止中はローカルログファイルから読込） |
| `muton_cli repl [--profile <name>] [--attach <ID\|url>] [options]` | ローカル対話エンジンを起動（`--attach` 指定時はリモート接続） |
| `muton_cli run [--profile <name>] [--attach <ID\|url>] [options] <file \| -e source>` | `.mtn` スクリプトを実行（`--attach` 指定時はリモート実行） |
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
| `:ls [path] [-R \| --depth N] [-l]` / `:objects` | Object Graph を 1 階層ずつ表示（`path` で絞り込み、`-R` / `--depth N` で展開、`-l` で値を切り詰めない） |
| `:count [path]` | `path` 配下の値の数を表示 |
| `:graph` / `:history` | Undo / Redo 履歴ツリーを表示 |
| `:undo` / `:redo` | 1 バージョン戻る／進む |
| `:transact` / `:rollback` | トランザクション・セーブポイントの開始／巻き戻し |
| `:commit` | 現在状態を確定し、Undo バッファーを解放 |
| `:save [file]` / `:load [file]` | ルート状態を手動保存／復元 |
| `:ir` / `:uml [kind] [format]` | エンジンまたは特定バウンダリの Block IR / UML を表示（スクリプト内からも `app:uml;` / `app:ir;` として実行可能） |
| `:logs [N]` | エンジンの直近イベントログを表示（既定 50 件） |
| `:public [host:port]` | この `mutonse` を gRPC で外部公開 |
| `:connect <mutonse.id \| url>` | 別ノードへ接続（`:disconnect` で切断） |
| `:register <name> <url>` / `:services` | gRPC サービスメッシュへ登録／一覧表示（`:unregister` で解除） |
| `:wasm <ns> <file.wasm>` | Wasm プラグインをロード |
| `:detach` | リモート REPL から切断（`muton_se` は稼働を継続） |
| `:shutdown` | 接続中の `muton_se` をピア同期・オーナー離脱・状態保存してグレースフル終了 |
| `:quit` | REPL を終了（`muton_cli` が非 `permanent` で起動した `muton_se` も同時にグレースフル終了） |

---

## 3. 状態ファイルの永続化とユーザーデータ領域

複数エンジン・複数ユーザー間の衝突を防ぐため、デフォルトではユーザー別のデータ領域（Windows: `%LOCALAPPDATA%\muton\`、Unix: `$HOME/.muton/`）にエンジン ID ごとに分離して保存されます：

- **プロファイル**: `<user_data_dir>/profiles/<name>.conf`（既定: `default.conf`）
- **状態スナップショット**: `<user_data_dir>/state/<engine_id>.bin`
- **管理トークン**: `<user_data_dir>/run/<engine_id>.token`
- **イベントログ**: `<user_data_dir>/logs/<engine_id>.log`

保存先の優先順位：`--no-state` > `--state <file>` > `--state-dir <dir>` > 環境変数 `MUTON_STATE_DIR` > ユーザー別デフォルト。

`v0.4.0` からは、値だけでなく `func`・`const`・型・freeze も保存されます。同じファイルを `--state` で 2 回実行すると、2 回目の `const` は同じ値なら通り、違う値ならエラーになります。状態ファイルを復元できないときは終了コード 1 で止まります（ファイルは変わりません）。

失敗したときは、確定済みの `{}` の変更だけが保存されます（`v0.4.1`）。終了コードを自分で選ぶには `muton.process:exit(code)` を使います。

一度だけ動かして一時状態を残したくないときは `muton_cli run --oneshot <file>` を使います。ファイル直下の変数と `func` は終了時に消え、`public` / `protected` のドット区切りの名前と `public shared` は残ります。`--attach <ID>` と組み合わせると、常駐エンジンの側で同じように片付けます。

状態を使わずに実行するには：

```powershell
cargo run -p muton-cli -- run --no-state examples/hello.mtn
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
cargo run -p muton-cli -- uml --kind sequence --format mermaid examples/counter_demo.mtn
```

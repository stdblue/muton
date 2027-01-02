# スクリプト言語 MuTON (`version 0.4.1`)

**MuTON : The Multi-Threaded Object Notation**

> 「今、Perl を越える厳格な手抜き言語」を目指した。

> [!WARNING]
> **ver. 0.x 系は開発途上のため、マイナー／パッチ更新であっても破壊的な変更（Breaking Changes）を含む場合があります。** 常に最新バージョンをご利用ください。

---

## コンセプト（と、いくつかの懺悔）

`muton` は単なるスクリプト言語ではありません。複数のスクリプトエンジン（`mutonse`）が協調して形成する **「オブジェクトの海」を操作するためのマルチスレッド実行環境** です。

この言語には、大きく 3 つの「正体不明な魅力（あるいは不安）」があります：

1. **JavaScript のパチもののようなオブジェクト生成**  
   `user { var name = "Alice"; }` や `user["role"] = "admin";` のように、見た目はどこかで見た動的オブジェクトそのものです。しかしプロトタイプチェーンも参照（リファレンス）もありません。裏側では**すべてが独立したメモリバウンダリー**であり、勝手に Undo されたり、`freeze` されたり、gRPC で隣のマシンへ飛んでいったりします。
2. **スクリプトで書ける C++ のような不安**  
   `stdout << "Hello, World!" << endl;` や `const`、`contract`、`func Name<T : Serializable>` など、そこはかとなく漂う C++ 臭。「ちょっとログを処理したいだけなのに、なんで私は今契約とロック境界を書いているんだろう？」という軽い不安に襲われますが、仕様上は**「似非 C++」と割り切っている**ので安心（？）してください。
3. **Plan 9 への哀悼の意**  
   かつて偉大な OS **Plan 9 from Bell Labs** は「すべてはファイルである（Everything is a file）」と説き、9P でネットワークを透過的に結びました。`muton` はその孤高の精神に深々と敬礼し、静かに花を手向けつつこう宣言します――**「この言語にはリファレンスは存在しない。すべてがメモリバウンダリーである」**。（※なお、残念ながら `cat /net/tcp/clone` はできません。）

---

## マニフェスト

- **直ぐに書け、すぐ止まる。**（よく止まる、すぐ直る）
- **遅いけど、楽しい。**（実行前スナップショットをクローン → 成功時のみ Object Graph へアタッチ）
- **リファレンスは存在しない。全てがメモリバウンダリー。**
- **スクリプト実行オブジェクトは Undo / Redo を実現します。**（`commit` で確定・起動時復元＆終了時自動保存）
- **オブジェクトをローカルマシンとインターネット上で共有。**（gRPC `public` / `public shared` + HLC/ETag 同期）
- **スクリプトはオブジェクト図を実現するべき。**（コードから Mermaid / PlantUML 図を自動生成）

---

## 30 秒ツアー

```muton
import muton.collection;
import muton.json;
import muton.str;

// オブジェクト＝名前空間＝メモリバウンダリー＝そのまま辞書
public user {
    var name = "  alice  ";
    var age = 30;
}

// Perl 風パイプラインで整形しつつ、失敗時は実行前へ自動ロールバック
user.name = user.name >> muton.str:trim >> muton.str:upper;
user["role"] = "admin";

var config_host = "__MISSING__"
    >> muton.env:get
    >> recover (err) { return "localhost"; };

stdout << user:to_json << " @ " << config_host << endl;
```

---

## クイックスタート & コマンドラインの使い方

### ビルド / 配布パッケージ生成

本スクリプト実行環境は Rust で作成しています。

```powershell
# 開発ビルド
cargo build --workspace

# 配布パッケージ（dist/muton-0.4.1-windows-x86_64/ および .zip）の生成
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

配布パッケージ内の `bin/`（または `target\release\`）に **`muton_se.exe`** と **`muton_cli.exe`** が生成されます。以下では `bin/` に `PATH` を通した状態（または直接パス指定）を前提にコマンド例を示します。

---

### 1. アーキテクチャ：`muton_se` と `muton_cli` は独立しています

`muton` は、オブジェクト空間（メモリバウンダリー）を保持する **実行環境サーバー（`muton_se.exe`）** と、そこへ gRPC（既定はローカル Named Pipe `pipe://muton_se_<id>`）経由で接続して操作する **クライアント（`muton_cli.exe`）** に分離されています。

- 稼働中の `muton_se` にアタッチした場合や、`--permanent` 付きで起動した場合は、`:detach` / `:quit` で CLI を終了しても `muton_se` は稼働を継続します（停止は `:shutdown` または `muton_cli stop`）。
- `--permanent` なしで `muton_cli` から自動起動した `muton_se` は、`:quit` 時に自動でグレースフル終了（状態保存して片付け）します。
- リモート実行・管理 RPC にはユーザー専用領域に保存される Bearer トークン認証が自動適用されます（他ユーザーや無認証 TCP からの不正操作を遮断）。

---

### 2. 基本的な起動・接続手順

#### (A) 一番簡単な始め方（引数なし `muton_cli`）

```powershell
muton_cli
# 常駐させたい場合:
# muton_cli --permanent
# 名前付きプロファイルを使う場合:
# muton_cli --profile dev
```

- 標準プロファイル `default`（初回起動時に固有 `engine_id` で自動作成）を読み込み、稼働中ならそのままアタッチ、未稼働なら `muton_se` を自動起動してアタッチします。
- `--permanent` 指定なし（かつプロファイル `permanent = false`）で自動起動した場合、`:quit` で抜けると起動した `muton_se` も自動で状態保存してグレースフル終了します（裏にプロセスを残しません）。

#### (B) `muton_se` をサーバー起動して `muton_cli` からアタッチ・停止する

```powershell
# ターミナル 1: 実行環境サーバーを起動（既定は default プロファイル・ローカル pipe://muton_se_<id> 待受）
# Ctrl+C または muton_cli stop / :shutdown でピア同期・オーナー離脱・状態保存してグレースフル終了します
muton_se --permanent --engine-id main_server
# 名前付きプロファイルを使う場合:
# muton_se --permanent --profile main
# ネットワーク越しに待ち受ける場合:
# muton_se --permanent --engine-id main_server --listen 0.0.0.0:50051

# ターミナル 2: 稼働中のローカル muton_se 一覧・プロファイル一覧・ログ表示・停止
muton_cli ps
muton_cli profiles
muton_cli attach main_server
muton_cli logs main_server
muton_cli stop main_server
```

アタッチ後の REPL では、スクリプトの対話実行に加えて `:<msg>`（`mutonse:<msg>` の省略形）でオブジェクト空間を検査・巻き戻しできます：

```text
muton[main_server]> public app { var count = 1; }
muton[main_server]> app.count = 42;
muton[main_server]> :ls
  [public] app/ (1)
muton[main_server]> :ls app
  [public] app.count = 42
muton[main_server]> :undo
muton[main_server]> :ls app
  [public] app.count = 1
muton[main_server]> :detach
```

#### (C) スクリプトファイルのワンショット実行 / 起動時ロード

```powershell
# ファイルを指定すると実行後に終了（<file> は --load <file> の省略形）
muton_se --no-state examples/hello.mtn

# --permanent と --load（またはファイル指定）を組み合わせると、
# スクリプトを実行したあとそのままサーバーモードで稼働を継続
muton_se --permanent --engine-id app_srv --load examples/collection_and_json.mtn

# 稼働中の muton_se に対してローカルのスクリプトファイルを送り込んで実行
muton_cli run --attach main_server examples/hello.mtn
```

---

### 3. 複数 `muton_se` 間の連携手順（`:connect`）

複数の `muton_se` を起動し、CLI から **`:connect`** を実行することで、異なる実行環境同士のオブジェクト空間を gRPC メッシュで接続できます。

```powershell
# ターミナル 1: ノード A を起動（ネットワーク公開例）
muton_se --permanent --engine-id node_a --listen 127.0.0.1:50051

# ターミナル 2: ノード B を起動
muton_se --permanent --engine-id node_b --listen 127.0.0.1:50052
```

**ターミナル 3（ノード A にアタッチして公開オブジェクトを作成）:**

```text
> muton_cli attach http://127.0.0.1:50051
muton[node_a]> public service { var status = "ready"; }
muton[node_a]> public shared room { var count = 10; }
```

**ターミナル 4（ノード B にアタッチして `:connect` でノード A へ接続）:**

```text
> muton_cli attach http://127.0.0.1:50052
muton[node_b]> :connect http://127.0.0.1:50051
connected to mutonse.node_a (http://127.0.0.1:50051)
muton[node_b]> :ls -R
  [public] mutonse.node_a.service.status = ready
  [public] room.count = 10
muton[node_b]> room.count = 20;
```

- `public` オブジェクトは接続先に `mutonse.<相手ID>.*` としてマウントされます。
- `public shared` オブジェクトはプレフィックスなしの統合名前空間として双方向同期されます（HLC + ETag CAS）。
- 接続解除は `:disconnect mutonse.node_a`、接続先一覧は `:peers` で確認できます。

---

### 4. コマンドライン早見表

#### `muton_se`（実行環境）

| コマンド / オプション | 説明 |
| :--- | :--- |
| `muton_se <file.mtn>` / `--load <file>` | スクリプトを実行（`--permanent` なしなら実行後に終了） |
| `--permanent` | サーバーモードで常駐待受（`Ctrl+C` または `:shutdown` / `muton_cli stop` でグレースフル終了） |
| `--profile <name>` | `<user_data_dir>/profiles/<name>.conf` を読み込み・初回自動作成（`--permanent` 時の既定: `default`） |
| `--engine-id <id>` | エンジン ID を明示上書き |
| `--listen <endpoint>` | 待受先を指定（既定: `pipe://muton_se_<id>`。TCP 公開時は `127.0.0.1:50051` / `0.0.0.0:50051`） |
| `--state <file>` / `--state-dir <dir>` / `--no-state` | 状態スナップショットの保存先指定／ディレクトリ指定／無効化（既定はユーザー別 `<user_data_dir>/state/<id>.bin`） |
| `--search-path <dir>` | ライブラリ検索パスを追加（既定で `./std`, `./lib`, 実行ファイル基準の `std/`, `lib/` を自動検索） |
| `--peer <url\|id>` | 起動時に自動接続する他 `muton_se` ピアを指定 |
| `-v` / `--verbose` / `-vv` / `-q` / `--log-level` / `--log-file` | イベントログのレベル・ファイル出力先を制御（既定: `info`、常駐時ログファイル `<user_data_dir>/logs/<id>.log`） |

#### `muton_cli`（クライアント CLI）

| コマンド | 説明 |
| :--- | :--- |
| `muton_cli [--profile <name>] [--permanent] [-v]` | 対象プロファイル（既定 `default`）に接続または起動（非 `permanent` 起動時は `:quit` で自動停止） |
| `muton_cli ps` / `muton_cli profiles` | 稼働中のローカル `muton_se` 一覧／作成済みプロファイル一覧を表示 |
| `muton_cli attach [--token <token>] <ID \| url>` | 稼働中の `muton_se` に gRPC アタッチしてリモート REPL を開始 |
| `muton_cli stop [--profile <name>] [<ID>... \| --all]` | 稼働中の `muton_se` をグレースフル終了（引数なしは `default` を停止） |
| `muton_cli logs [--profile <name>] [-n <count>] [<ID>]` | エンジンの直近イベントログを表示（停止中はローカルログファイルを参照） |
| `muton_cli run [--profile <name>] [--attach <ID\|url>] <file \| -e code>` | ローカルまたは稼働中 `muton_se` 上でスクリプトを実行 |
| `muton_cli repl [--profile <name>]` | スタンドアロンのローカル対話エンジンを起動 |
| `muton_cli parse / ir / uml <file>` | AST・Block IR・UML 図（Mermaid / PlantUML）を出力 |

---

## 基本機能セット（v0.4.1）

| カテゴリ | 内容 |
| :--- | :--- |
| **言語コア** | 明示キャプチャ付きラムダ式（引数位置限定、ADR-020）・`:clone`、`>>` で連鎖できる配列の高階操作（`muton.array`、ADR-021）、非 `null` 保証・初期化必須・プリミティブ 6 型（`integer`/`float`/`string`/`bool`/`byte`/`array`）とバイト列 `byte[]`、`var` / `const`、`warding` vs `unwarded`、`private` / `protected` / `public` / `public shared`、オブジェクト宣言契約（`obj : Contract`）＋ `func<T : Contract>`（固定長引数・戻り値型制約）、`loop`（先頭 `define` / 直下 `condition` / 単一セーフポイント、`while`/`for`/`foreach`/`do-while`/`if`/`switch` の `const`・複数 `case`）、`//! muton:*` ヘッダ |
| **動的エラー回復** | `throw` なしのトランザクショナル `try { ... } recover (err)` / `retry(N)` / `>> recover` ＋緊急脱出 `bail` ＋構造化読み取り専用 `err`（`err.code` / `err.user_code` / `err.retryable`） |
| **実行環境 (`mutonse`)** | `muton_se` / `muton_cli` 分離構成、Named Pipe / TCP gRPC、Object Graph（Undo/Redo/`commit`/`transact`）、Promise DAG 並列スケジューラ、3 ブロック IR、起動時復元／終了時自動保存、UML 生成（Mermaid / PlantUML） |
| **標準ライブラリ (`.mtn`)** | `muton.collection`（`Collection` / `Dictionary`）、`muton.serializable`（`Serializable`）、`muton.freezable`（`Freezable`）、`muton.clonable`（`Clonable`）、`muton.json`（`muton.json.NULL` 隔離）・`muton.toml`・`muton.yaml`、`muton.streamable`（`Streamable` / `ReadableStream`） |
| **標準ライブラリ (Rust)** | `muton.stdio`（`read_line`/`is_eof`/`lines`）, `muton.fs`（読み書き・追記・バイナリ・原子的な置き換え・フォルダー操作）, `muton.bytes`, `muton.compress`（gzip / zlib）, `muton.csv`, `muton.random`, `muton.process`（終了コード）, `muton.path`, `muton.str`（`EOF`・キャッシュ正規表現・`format` / `pad_left` / `pad_right` / `format_num`）, `muton.array`（`map`/`filter`/`reduce`/`sort_by` などの高階操作・添字走査）, `muton.math`（ビット論理演算・統計・ベクトル含む）, `muton.time`（固定長カレンダー・ISO-8601）, `muton.env`, `muton.http`（HTTP/1.1 クライアント・通信結果の分類）, `muton.net`（通信の期限） |
| **拡張・分散・AI** | Wasm プラグイン（`wasmi` + Protobuf ABI）、gRPC メッシュ（`MutonPlugin` / `MutonseMesh` + HLC/ETag）、`muton-plugin-curl`、`muton-plugin-mcp`（MCP Server） |

---

## ドキュメント & サンプル

- **入門ガイド**: [docs/getting-started.md](docs/getting-started.md)
- **言語仕様**: [docs/muton-script.md](docs/muton-script.md) / [docs/grammar.ebnf](docs/grammar.ebnf)
- **標準ライブラリ**: [docs/stdlib.md](docs/stdlib.md)
- **実行環境・分散メッシュ**: [docs/mutonse.md](docs/mutonse.md)
- **拡張機能・MCP 連携**: [docs/extensions.md](docs/extensions.md)
- **全体マニフェスト**: [docs/concept.md](docs/concept.md)
- **設計検討記録 (ADR)**: [docs/design-decisions.md](docs/design-decisions.md)
- **コーディングルール（制作者ポリシー）**: [docs/coding-style.md](docs/coding-style.md)
- **ロードマップ（v1.0.0 に向けた実装計画）**: [docs/roadmap.md](docs/roadmap.md)
- **将来実装検討事項（Dapr / 分散連携 / セキュリティ）**: [docs/future-considerations.md](docs/future-considerations.md)
- **LLVM JIT セットアップ（任意）**: [docs/llvm-setup.md](docs/llvm-setup.md)
- **サンプル集**: [examples/](examples/)
- **LLM 向け資料**: [llms.txt](llms.txt)（言語の要点を 1 ファイルに）/ [examples/llm/](examples/llm/README.md)（慣用サンプル集）/ [docs/llm/good-vs-bad.md](docs/llm/good-vs-bad.md)（良い例・悪い例）

---

## ライセンス

[MIT License](LICENSE)

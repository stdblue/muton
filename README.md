# スクリプト言語 MuTON (`version 0.1.0`)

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
   かつて偉大な OS **Plan 9 from Bell Labs** は「すべてはファイルである（Everything is a file）」と説き、9P でネットワークを透過的に結びました。`muton` はその孤高の精神に深々と敬礼し、静かに花を手向けつつこう宣言します――**「この言語にはリファレンスは存在しない。すべてがメモリバウンダリーである」**。（※なお、残念ながら `cat /net/tcp/clone` はできませんし、おやつは 300 円までです。バナナはおやつに含みません。）

---

## マニフェスト

- **直ぐに書け、すぐ止まる。**（よく止まる、すぐ直る）
- **遅いけど、楽しい。**（実行前スナップショットをクローン → 成功時のみ Object Graph へアタッチ）
- **リファレンスは存在しない。全てがメモリバウンダリー。**
- **スクリプト実行オブジェクトは Undo / Redo を実現します。**（`commit` で確定・起動時復元＆終了時自動保存）
- **オブジェクトをローカルマシンとインターネット上で共有。**（gRPC `public` / `public share` + HLC/ETag 同期）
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
    >> recover (err) { out << "localhost"; };

stdout << user:to_json << " @ " << config_host << endl;
```

---

## クイックスタート & コマンドラインの使い方

### ビルド / 配布パッケージ生成

本スクリプト実行環境は Rust で作成しています。

```powershell
# 開発ビルド
cargo build --workspace

# 配布パッケージ（dist/muton-0.1.0-windows-x86_64/ および .zip）の生成
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

配布パッケージ内の `bin/`（または `target\release\`）に **`muton_se.exe`** と **`muton_cli.exe`** が生成されます。以下では `bin/` に `PATH` を通した状態（または直接パス指定）を前提にコマンド例を示します。

---

### 1. アーキテクチャ：`muton_se` と `muton_cli` は独立しています

`muton` は、オブジェクト空間（メモリバウンダリー）を保持する **実行環境サーバー（`muton_se.exe`）** と、そこへ gRPC（既定はローカル Named Pipe `pipe://muton_se_<id>`）経由で接続して操作する **クライアント（`muton_cli.exe`）** に分離されています。

- `muton_cli` を `:detach` / `:quit` で終了しても、サーバーモード（`--permanent`）の `muton_se` はオブジェクト状態を保持したまま稼働し続けます。
- 別のターミナルや、TCP 公開（`--listen 0.0.0.0:50051`）したネットワーク上の別マシンからも `muton_cli attach` で再接続・操作できます。

---

### 2. 基本的な起動・接続手順

#### (A) 一番簡単な始め方（引数なし `muton_cli`）

```powershell
muton_cli
```

- 稼働中の `muton_se` が 0 件の場合、`Start a new muton_se and attach? [Y/n]:` と確認し、`Y` でバックグラウンドに `muton_se --permanent` を自動起動してアタッチします。
- 1 件以上の `muton_se` が稼働している場合は、接続先（または新規起動）を確認・選択してアタッチします。

#### (B) `muton_se` をサーバー起動して `muton_cli` からアタッチする

```powershell
# ターミナル 1: 実行環境サーバーを起動（既定はローカル pipe://muton_se_<id> 待受）
# Ctrl+C でルート状態を保存してグレースフル終了します
muton_se --permanent --engine-id main_server
# 設定ファイルを使う場合:
# muton_se --permanent --config examples/muton_se.conf
# ネットワーク越しに待ち受ける場合:
# muton_se --permanent --engine-id main_server --listen 0.0.0.0:50051

# ターミナル 2: 稼働中のローカル muton_se の ID 一覧を表示
muton_cli ps
# => main_server

# ID を指定して gRPC アタッチ（ネットワーク上のサーバーは http://host:port を指定）
muton_cli attach main_server
```

アタッチ後の REPL では、スクリプトの対話実行に加えて `:<msg>`（`mutonse:<msg>` の省略形）でオブジェクト空間を検査・巻き戻しできます：

```text
muton[main_server]> public app { var count = 1; }
muton[main_server]> app.count = 42;
muton[main_server]> :ls
  [public] app.count = 42
muton[main_server]> :undo
muton[main_server]> :ls
  [public] app.count = 1
muton[main_server]> :detach
```

#### (C) スクリプトファイルのワンショット実行 / 起動時ロード

```powershell
# ファイルを指定すると実行後に終了（<file> は --load <file> の省略形）
muton_se --no-state examples/hello.muton

# --permanent と --load（またはファイル指定）を組み合わせると、
# スクリプトを実行したあとそのままサーバーモードで稼働を継続
muton_se --permanent --engine-id app_srv --load examples/collection_and_json.mtn

# 稼働中の muton_se に対してローカルのスクリプトファイルを送り込んで実行
muton_cli run --attach main_server examples/hello.muton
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
muton[node_a]> public share room { var count = 10; }
```

**ターミナル 4（ノード B にアタッチして `:connect` でノード A へ接続）:**

```text
> muton_cli attach http://127.0.0.1:50052
muton[node_b]> :connect http://127.0.0.1:50051
connected to mutonse.node_a (http://127.0.0.1:50051)
muton[node_b]> :ls
  [public] mutonse.node_a.service.status = ready
  [public] room.count = 10
muton[node_b]> room.count = 20;
```

- `public` オブジェクトは接続先に `mutonse.<相手ID>.*` としてマウントされます。
- `public share` オブジェクトはプレフィックスなしの統合名前空間として双方向同期されます（HLC + ETag CAS）。
- 接続解除は `:disconnect mutonse.node_a`、接続先一覧は `:peers` で確認できます。

---

### 4. コマンドライン早見表

#### `muton_se`（実行環境）

| コマンド / オプション | 説明 |
| :--- | :--- |
| `muton_se <file.mtn>` / `--load <file>` | スクリプトを実行（`--permanent` なしなら実行後に終了） |
| `--permanent` | サーバーモードで常駐待受（`Ctrl+C` で状態保存してグレースフル終了） |
| `--config <file>` | 実行時設定ファイル（`key = value` 形式、例: `examples/muton_se.conf`）を読み込み |
| `--engine-id <id>` | エンジン ID を明示指定 |
| `--listen <endpoint>` | 待受先を指定（既定: `pipe://muton_se_<id>`。TCP 公開時は `127.0.0.1:50051` / `0.0.0.0:50051`） |
| `--state <file>` / `--no-state` | 状態スナップショットの保存先指定／永続化の無効化 |
| `--search-path <dir>` | ライブラリ検索パスを追加（既定で `./std`, `./lib`, 実行ファイル基準の `std/`, `lib/` を自動検索） |
| `--peer <url\|id>` | 起動時に自動接続する他 `muton_se` ピアを指定 |

#### `muton_cli`（クライアント CLI）

| コマンド | 説明 |
| :--- | :--- |
| `muton_cli`（引数なし） | 稼働中 `muton_se` の確認・選択、または新規起動してアタッチ |
| `muton_cli ps` | ローカルで待ち受け中の `muton_se` の ID 一覧を 1 行ずつ出力 |
| `muton_cli attach <ID \| url>` | 稼働中の `muton_se` に gRPC アタッチしてリモート REPL を開始 |
| `muton_cli run [--attach <ID\|url>] <file \| -e code>` | ローカルまたは稼働中 `muton_se` 上でスクリプトを実行 |
| `muton_cli repl` | スタンドアロンのローカル対話エンジンを起動 |
| `muton_cli parse / ir / uml <file>` | AST・Block IR・UML 図（Mermaid / PlantUML）を出力 |

---

## 基本機能セット（v0.1.0）

| カテゴリ | 内容 |
| :--- | :--- |
| **言語コア** | `var` / `const`、`ward`（境界ロック）vs `object`（変数ロック）、`private` / `protected` / `public` / `public share`、`func<T : Contract>`、`loop`（`define` / 任意位置・複数 `condition`、`while`/`for`/`foreach`/`if`/`switch`）、`//! muton:*` ヘッダディレクティブ |
| **動的エラー回復** | `throw` なしのトランザクショナル `try { ... } recover (err)` / `retry(N)` / `>> recover`（失敗時はブロック実行前へ完全ロールバック） |
| **実行環境 (`mutonse`)** | `muton_se` / `muton_cli` 分離構成、Named Pipe / TCP gRPC、Object Graph（Undo/Redo/`commit`/`transact`）、Promise DAG 並列スケジューラ、起動時復元／終了時自動保存、UML 生成（Mermaid / PlantUML） |
| **標準ライブラリ (`.mtn`)** | `muton.collection`（`Collection` / `Dictionary`）、`muton.serializable`（`Serializable`）、`muton.freezable`（`Freezable`）、`muton.json`、`muton.streamable`（`Streamable` / `ReadableStream`） |
| **標準ライブラリ (Rust)** | `muton.stdio`, `muton.fs`, `muton.str`（キャッシュ正規表現）, `muton.math`（統計・ベクトル含む）, `muton.time`（カレンダー・ISO-8601）, `muton.env` |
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

---

## ライセンス

[MIT License](LICENSE)

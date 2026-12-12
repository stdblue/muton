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

## クイックスタート

### ビルド

本スクリプト実行環境は Rust で作成しています。  

```powershell
cargo build --workspace
```

### 実行環境（`muton_se`）とクライアント（`muton_cli`）

`muton` は **実行環境（`muton_se`）** と **クライアント（`muton_cli`）** に分離されています：

```powershell
# 1. ワンショット実行（<file> は --load <file> の省略形。実行後に終了）
cargo run -p mutonse --bin muton_se -- --no-state examples/hello.muton

# 2. サーバーモード起動（--permanent で常駐、既定はローカル pipe://muton_se_<id> 待受）
#    Ctrl+C で状態保存してグレースフル終了。ネットワーク公開したいときは --listen 0.0.0.0:50051
cargo run -p mutonse --bin muton_se -- --permanent --config examples/muton_se.conf

# 3. 稼働中のローカル muton_se の ID 一覧を取得し、ID 指定で gRPC アタッチ
cargo run -p muton-cli --bin muton_cli -- ps
cargo run -p muton-cli --bin muton_cli -- attach main_server

# リモート muton_se 上でスクリプトファイルを直接実行することも可能
cargo run -p muton-cli --bin muton_cli -- run --attach main_server examples/hello.muton
```

### ローカル対話エンジン（スタンドアロン REPL）の起動

```powershell
cargo run -p muton-cli --bin muton_cli -- repl
```

REPL 内では `:<msg>`（`mutonse:<msg>` の省略形）でオブジェクト空間をそのまま検査・巻き戻しできます：

```text
muton> public app { var count = 1; }
muton> app.count = 42;
muton> :ls
  [public] app.count = 42
muton> :undo
muton> :ls
  [public] app.count = 1
muton> :uml object mermaid
muton> :quit
```

### スクリプトファイルの実行

```powershell
cargo run -p muton-cli -- run --no-state examples/hello.muton
cargo run -p muton-cli -- run --no-state examples/collection_and_json.mtn
```

---

## 基本機能セット（v0.1.0）

| カテゴリ | 内容 |
| :--- | :--- |
| **言語コア** | `var` / `const`、`ward`（境界ロック）vs `object`（変数ロック）、`private` / `protected` / `public` / `public share`、`func<T : Contract>`、`loop`（`while`/`for`/`foreach`/`if`/`switch`） |
| **動的エラー回復** | `throw` なしのトランザクショナル `try { ... } recover (err)` / `retry(N)` / `>> recover`（失敗時はブロック実行前へ完全ロールバック） |
| **実行環境 (`mutonse`)** | Object Graph（Undo/Redo/`commit`/`transact`）、Promise DAG 並列スケジューラ、起動時復元／終了時自動保存、UML 生成（Mermaid / PlantUML） |
| **標準ライブラリ (`.mtn`)** | `muton.collection`（`Collection` / `Dictionary`）、`muton.serializable`（`Serializable`）、`muton.freezable`（`Freezable`）、`muton.json`（`to_json` / `load_json`） |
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
- **ロードマップ（v0.2.0 課題）**: [docs/roadmap.md](docs/roadmap.md)
- **将来実装検討事項（Dapr / 分散連携 / セキュリティ）**: [docs/future-considerations.md](docs/future-considerations.md)
- **LLVM JIT セットアップ（任意）**: [docs/llvm-setup.md](docs/llvm-setup.md)
- **サンプル集**: [examples/](examples/)

---

## ライセンス

[MIT License](LICENSE)

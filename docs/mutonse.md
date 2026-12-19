# muton script engine (`mutonse`) 仕様書（実行環境仕様）

**`mutonse`**（muton script engine）は、オブジェクトの海を構成し、`muton script` から変換された処理機（ブロック）をマルチスレッドで安全に実行するランタイム環境です。  
設計方針：**「直ぐに書け、すぐ止まる。」「よく止まる、すぐ直る」「遅いけど、楽しい。」**

---

## 1. オブジェクトの海とメモリ空間

- 複数の `mutonse` インスタンスが **オブジェクトの海** を構成する。
- **オブジェクト ＝ 名前空間 ＝ メモリバウンダリー ＝ ロック単位（`warding`）**。
- 各 `mutonse` は起動時に一意かつ muton 識別子として有効なエンジン ID（例: `e_<16桁16進数>`）を発行する。`mutonse` のプロパティ（`mutonse.id`、公開設定 `private`/`public` 等）はエンジン設定として管理され、ルートメモリ空間（オブジェクトグラフ）とは分離される。
- REPL やエンジン内における `this` は自身のルートメモリ空間（`mutonse.<engine_id>`）を指す。
- 各オブジェクトは `mutonse.<engine_id>.<path>` 形式の完全修飾パスで識別され、他エンジンが生成したオブジェクト空間へ接続する際の接続先名前空間として `mutonse.<target_engine_id>` を用いる。

---

## 2. オブジェクトグラフ・Undo/Redo・`commit`

- `mutonse` は処理適用ごとに「実行前」と「実行後」のオブジェクト更新をシーングラフ状のツリー（**オブジェクトグラフ**）として保持する。
- 副作用を伴う操作は、実行前のメモリ状態をクローンして加工し、完了後にオブジェクトグラフへアタッチする。
- 前状態を保持・切替できるため **Undo / Redo** を実現する。
- メモリ肥大化を防ぐため、`commit` によって現在のオブジェクトグラフを確定し、不要な Undo バッファーを削除する。
  - **通常のスクリプト実行（非 REPL）**: 明示的な `commit` / `undo` / `transact` は使用せず、`try` / `retry` / `>> recover` による失敗時ロールバックが**実行状態で発生する唯一の rollback 処理**となる（回復修飾子なしの失敗時はクローンをアタッチせず Fail-Fast 停止）。
    - ロールバックが戻すのはオブジェクトグラフ上の未確定の変更だけで、ファイル出力・ネットワーク・`stdout` などの外部 I/O は取り消さない（[ADR-019](design-decisions.md#adr-019-ロールバックはエンジン内の未確定変更だけを戻し外部-io-は取り消さない)）。Undo / Redo も同様に外部 I/O を逆転させない。
  - **インタラクティブ実行（対話環境）**: `mutonse` に対するメッセージング（`mutonse:ls` / `mutonse:commit` / `mutonse:undo` / `mutonse:transact` 等、REPL 省略形 `:ls` / `:commit`）として操作機能を提供する。
    - **`mutonse:ls [path] [-R | --depth N] [-l]`**（別名 `objects`）: Object Graph の一覧。オブジェクト数が多くても一覧として読めるよう、既定では 1 階層だけを表示する（v0.2.0 で変更。それまでは全パスを値付きで全件表示していた）。
      - `path` を指定すると、そのパス自身と配下（`path.*`）だけを表示する。範囲はスクリプト側の `path:ls` と同じ（`bank` は `bankrupt` を含まない）。省略時はエンジン全体。
      - さらに子を持つバウンダリーは `bank.vault/ (2)` のように畳み、括弧内に直下の子の数を示す。`-R`（`--recursive`）で全階層、`--depth N`（N ≥ 1、`--depth=N` も可）で N 階層まで展開する。
      - 値は既定で 1 行に収まるよう 60 文字で切り詰め（`... (+残り文字数 chars)`）、改行・タブは `\n` `\t` で表す。`-l`（`--long`）で切り詰めずに表示する。短いオプションは `-lR` のようにまとめて書ける。
      - 可視性 `[public]` / `[protected]` は値の行にも畳んだ行にも付ける。該当がなければ `(no objects under <path>)`。未知のオプションや 2 つ目のパスは使い方を返してエラーにする。
      - トップレベル変数は `mutonse.<engine_id>.<script>` 配下にあるため、`:ls mutonse.<engine_id>.<script>` で見る。
      - 子が 1 つだけの階層の連鎖を 1 行にまとめる表示（`mutonse.<engine_id>.<script>/ (1)` のような詰め表示）は採用しない。階層ごとの出力形式が状況で変わり、コマンド出力を使ったデータ処理がしにくくなるため（うぇね決定 2026-12-19）。
    - **`mutonse:count [path]`**: `path` 自身と配下の値の数を返す（スクリプト側の `path:count` と同じ数え方。省略時はエンジン全体）。`:ls` の前に件数を確かめる用途。

---

## 3. 実行パイプライン（6 ステップ）と Promise スケジューラ

`mutonse` は受け取ったブロック群を以下の手順で実行する：

1. スクリプトをブロック化（処理機を生成）。
2. ブロック外部から参照するオブジェクト（`[in]`）を明確化。
3. ブロック外部へ加工・出力するオブジェクト（`[out]`）を明確化。
4. 対象オブジェクトをオブジェクトグラフ上にコピー。
5. スレッドプールからスレッドを取得し、ブロックを実行（LLVM JIT / `inkwell`）。
6. 出力となるオブジェクトをオブジェクトグラフにアタッチ。

### 依存解決と並列化
- ブロック間にデータ依存（`[out]` → `[in]` 等）がある場合は、**Promise のような依存チェーン（DAG）** を形成して順次実行する。
- 依存関係のないブロック同士はスレッドプール上で並列実行する。

---

## 4. 並行制御・ロックモデル

### 4.1 ロックモード（デフォルト vs `strict` 変数）
- **同一スクリプト内の Promise 依存チェーン**: 読み→書き・書き→読み・書き→書きの依存はソース順に並べ、前ブロックの `[out]` アタッチ完了を待機する。既定の `warding` では、親バウンダリーを書くブロック同士もソース順に逐次化される。
- **依存関係のない別スレッド／別スクリプトからのアクセス**:
  - **デフォルト**: Read はロックしない。ブロックはロック取得後に取ったスナップショットを読む。Write は 4.2 の粒度で排他ロック。
  - **`strict` 変数（[ADR-018](design-decisions.md)）**: `strict var` で宣言した変数に触るブロックは、Read でも Write でもその変数を排他ロックする（共有読み取りなし）。ロックはブロック開始時に他のロックと一緒に取得し、確定（`[out]` アタッチ完了）または破棄まで保持する。
  - ブロック修飾子としての `strict` は廃止した。読み取りロック一般は導入しない。strict 変数は、書かないバウンダリーの値を読んで別の場所へ書く write skew を防ぐためのもの。

### 4.2 ロック粒度（`warding`）
- **デフォルト（`warding` 有効）**: 対象変数が属する **親メモリバウンダリー全体** を排他ロックする。
- **`warding` 解除時**: 親バウンダリーに意図ロック（共有）＋対象変数に排他ロックを掛ける階層ロックにより、同一バウンダリー内の別変数への並列アクセスを安全に許可する。
- **strict 変数**: 変数に排他ロック、親バウンダリーに意図ロックを掛ける。`warding` では、親バウンダリーを書くブロック（バウンダリー全体の排他）と衝突し、同じバウンダリーの通常変数を読むだけのブロックとは衝突しない。`unwarded` では、変数単位の排他ロックが読み取りにも及ぶ。
- デッドロック回避のため、複数ロック（strict 変数のロックを含む）は正規化順序（ID 昇順等）でまとめて取得する。

---

## 5. gRPC によるエンジン間共有とオブジェクトメッシュ

- **`mutonse` 自身の公開レベル**: デフォルトは `private`（外部非公開・gRPC 未起動）。`--public` 指定時（または対話コマンド `:public`）のみ gRPC サーバを起動し、ローカルレジストリへ登録して外部接続を受け付ける。
- 同一マシン内（およびネットワーク上）で公開起動した `mutonse` 同士は **gRPC**（Rust 実装: `tonic` + `prost`）で相互通信する。
- 公開レベルが `public` のオブジェクトは、他の `mutonse` からも gRPC 経由で取得・変更できる。
- **オブジェクトメッシュ（Object Mesh）と同期モデル**:
  - `public` オブジェクトは他ノードから `mutonse.<owner_id>.*` としてマウント（所有者明示型）、`public shared` 宣言された名前空間はプレフィックスなしの統合名前空間として複数 `mutonse` 間で双方向ジョイン同期される（更新・`:delete` 削除・`:freeze`/`:unfreeze` 凍結状態のすべてを伝搬）。
  - **プロトコル分離とクリーンアップ**: プラグイン呼び出しは最小の単一 RPC サービス `MutonPlugin`（`CallMessage`）に分離し、エンジン終了時のローカルレジストリ自動削除・`:unregister` サービス離脱ゴシップ・ピア切断時（`:disconnect` 含む）の自動クリーンアップを備える。
  - **新旧判定（HLC `u64`）**: 上位 48bit（Unix ms）＋下位 16bit（論理カウンタ）の Hybrid Logical Clock と `origin_engine_id` による全順序 LWW で、バージョン番号の爆発や再起動時の逆行なしに古い更新を自動無視する。
  - **競合検知（ETag 64bit コンテンツハッシュ）**: 値と凍結状態から決定的に算出する ETag を `PutObjectRequest.expected_etag` に添えることで、楽観的ロック（CAS）による競合検知→Fail-Fast（`retry / recover` での再試行）を実現する。
- リモート通信の失敗・タイムアウト時は、実行中のクローンをオブジェクトグラフへアタッチせず破棄して安全に停止する（「よく止まる、すぐ直る」）。

---

## 6. ライブラリ・ネイティブ拡張アーキテクチャ（詳細は [extensions.md](extensions.md)）

muton スクリプト側からはすべて統一的なメッセージング構文（`<namespace>:<func>(args...)`）で呼び出し、裏側を以下の 3 層で使い分ける：

1. **基本拡張（Wasm プラグイン — `wasmi`）**: 単一 `.wasm` ファイルによるポータブルかつサンドボックス隔離された計算拡張（トラップしても `mutonse` 本体は落ちない）。※ C-ABI FFI（`.dll`/`.so`）は安全性（「よく止まる、すぐ直る」）の観点から当面非推奨とする。
2. **サードパーティ拡張（gRPC プラグイン）**: `MutonseMesh` と同系統の gRPC 経由で任意の言語（Rust / Python / Go / C++ 等）から機能提供（プロセス分離により「よく止まる、すぐ直る」を維持）。
3. **OS ネイティブ・高速処理（Rust 組み込み `NativeRegistry`）**: `muton.stdio`、`muton.fs`、`muton.memmap` など、低レイテンシ・OS 直接アクセスが必要な基盤機能。

---

## 7. LLVM JIT 実行基盤（Rust + `inkwell`）

- 処理系の実装言語は Rust、JIT バックエンドは LLVM（`inkwell`）。
- 初期 MVP ではタグ付き動的値（`Value` 型）＋型推論情報の保持から構築し、段階的に Julia 方式の実行時型特化 JIT コンパイルへ拡張する。

---

## 8. ルートオブジェクト状態のシリアライゼーション

- `mutonse` は起動時にルートオブジェクト状態（値・可視性 `private`/`protected`/`public`・`public` 名前空間）を Protobuf バイナリスナップショット（`RootStateSnapshot`）から自動復元し、終了時に原子的に保存する（一時ファイル経由のリネーム）。
- 複数エンジン・複数ユーザー間の衝突を防ぐため、デフォルト保存先はユーザー別・エンジン ID 別に分離される（Windows: `%LOCALAPPDATA%\muton\state\<engine_id>.bin`、Unix: `$HOME/.muton/state/<engine_id>.bin`、`0700`/`0600`）。優先順位は `--no-state` > `--state <file>` > `--state-dir <dir>` > `MUTON_STATE_DIR` > ユーザー別デフォルト。
- 他ノードからマウントしたリモートコピー（`mutonse.<other_id>.*`）は保存対象から除外し、前回セッションの REPL 変数は新しいエンジン ID へ自動リマップされる。
- CLI オプション：`--state <file>` / `--state-dir <dir>` で保存先を指定、`--no-state` で無効化。REPL からは `:save [file]` / `:load [file]` で手動保存・復元も可能。
- **オブジェクト単位の基本メソッド（`:serialize` / `:restore`）と `contract Serializable`**:
  - すべてのオブジェクト／名前空間に対し、テキスト形式（`MUTON_TEXT_V1`）または Protobuf バイナリ形式（`MTNB\x01`）で保存・復元できる。
  - 標準ライブラリ `std/muton/serializable.mtn` で `public contract Serializable { func serialize; func restore(data); }` を定義し、`to_text` / `to_binary` / `save_text` / `save_binary` / `load` を提供（各オブジェクト内で `func serialize` を定義してカスタム出力へオーバーライド可能）。
  - JSON 変換は言語構文（`{ "k": v }` 等）へ混ぜず、標準ライブラリ `std/muton/json.mtn`（`to_json` / `load_json`、内部は `Serializable` ＋ `muton.json` ネイティブ）として独立提供。コレクション操作は `std/muton/collection.mtn`（`contract Collection` / `Dictionary`）に統一。
  - インメモリ返却：`Obj:serialize`（テキスト）/ `Obj:serialize("binary")`（バイナリ）→ `Target:restore(data)`（パイプライン `Obj:serialize >> Target:restore;` も可）。
  - ファイル保存・復元：`Obj:serialize("text", "a.txt")` / `Obj:serialize("binary", "a.bin")`（拡張子 `.bin` は自動バイナリ判定）→ `Target:restore("a.bin")`（ヘッダによりテキスト／バイナリを自動判別して復元、Object Graph 経由のため Undo 可能）。

---

## 9. 実行時ユーザー認証・プロファイル・グレースフル終了・イベントログ（`v0.1.1` / ADR-006）

- **ユーザー別ランタイム領域**: Windows は `%LOCALAPPDATA%\muton\`、Unix は `$HOME/.muton/`（`0700`/`0600`）配下に `profiles/<name>.conf`、`state/<engine_id>.bin`、`run/<engine_id>.token`、`logs/<engine_id>.log` を分離配置する。
- **Bearer トークン認証（Phase 1）**: `Engine` 起動時に 256-bit ランダム管理トークンを生成し `run/<engine_id>.token` へ書き出す。`ExecCommand` / `ExecSnippet` の gRPC 呼び出しでは `authorization: Bearer <token>` の検証を必須とする（`muton_cli` はローカルのトークンファイルを自動読み込み、`--token` / `MUTON_ADMIN_TOKEN` 指定も可）。
- **グレースフル終了（`Engine::graceful_shutdown`）**: `Ctrl+C` または認証済み `:shutdown`（`muton_cli stop`）を受け取ると、進行中 gRPC をドレインしたうえで **① `public shared` 最新状態のピアフラッシュ → ② オーナーサービスの `unregister` ＆ `LeavePeer` RPC 送信（相手側の `mutonse.<peer_id>.*` マウント削除）→ ③ `save_state` → ④ エンドポイント・トークン削除** を順に実行する。
- **起動プロファイル（`--profile <name>`）**: 標準プロファイル `default` を中心とし、`muton_cli` が非 `permanent` で起動した `muton_se` は `:quit` / EOF 時に自動でグレースフル終了する。
- **構造化イベントログ**: `EventLogger` によりライフサイクル・認証・メッシュ・管理コマンドをリングバッファ（512 件）および `logs/<engine_id>.log` に記録し、`-v`/`--verbose`/`--log-level` で制御、`:logs [N]` および `muton_cli logs` で参照できる。

---

## 10. ループのトランザクション境界と協調的セーフポイント（[ADR-014](design-decisions.md)）

- **1 ループ ＝ 1 トランザクション ＝ 1 Promise ノード**: `loop`（および糖衣ループ）は入り口（`init`）で `[in]` 解決・ロック取得を行い、全反復完了後の出口（`finish`）で `[out]` アタッチ・ロック解放・Promise 解決を行う。途中のエラー・`bail`・キャンセル時はループ開始前スナップショットへ完全ロールバックし、後続の依存 Promise へ失敗を伝播させる。
- **ループヘッダ単一セーフポイント**: `define` 初期化直後・各反復本体前の単一箇所に、協調的スレッド切替（`yield` / `sleep(0)` 相当）＋キャンセルフラグ検査（`v0.6.0` で反復ハートビート更新・タイムアウト／`:cancel` 監視へ拡張）を自動配置する。初回突入・バックエッジ・全 `continue` 経路が必ず通過するため、無限ループ時も CPU／ロックの永久独占を防ぎ、検出時に安全に中断・ロールバック・ロック解放できる。

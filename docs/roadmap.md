# muton ロードマップ (`docs/roadmap.md`)

`v0.1.0` で基本機能セットが一通り揃いました。次期バージョン（`v0.2.0` 以降）に向けた課題を以下に整理します。

---

## v0.2.0 に向けた主要課題

### 1. オブジェクト配列・子バウンダリーの添字走査（最優先）
- **背景**: API レスポンス等で頻出する JSON のオブジェクト配列（`[{"id": 1, "name": "Alice"}, ...]`）やレコード一覧を、手動キー組み立て（`users["0.name"]`）なしで自然に扱えるようにする。
- **方針**: 「リファレンスなし・すべてがメモリバウンダリー」の公理を保ったまま、添字付き子バウンダリー（`users.0.name`）に対する構文糖 `users[0].name` および `foreach` での子バウンダリー走査、`muton.json` のオブジェクト配列完全対応を検討する。

### 2. 文字列フォーマット＆高速配列ライブラリ（`muton.array` ネイティブ化）
- 文字列補間（例: `"name=${user.name}"`）または `muton.str:format` の導入。
- パフォーマンス重視のため、`muton.str` / `muton.math` と同様に **Rust ネイティブ外部ライブラリ（例: `crates/muton-array` / `muton.array`）** として配列基本操作（`pop`, `slice`, `sort`, `reverse`, `unique`, `contains`, `flatten`, `zip` 等）を高速実装する。

### 3. 高階コレクション操作（`map` / `filter` / `reduce` / `sort_by` 等）のネイティブ対応
- `>>` パイプラインを途切れさせずに高速なコレクション変換を書けるよう、`muton.array`（第 3 層 Rust ネイティブ）側で高階ループを駆動する設計（既存の `func` / メッセージ指定、または軽量ラムダとの併用）を検討する。

### 4. 外部副作用（I/O・HTTP・gRPC）の実行順序規約の明確化
- 独立ブロックの自動並列化と、ファイル I/O や外部 HTTP 呼び出しなどデータ依存が見えにくい外部副作用の順序保証（例：暗黙の I/O トークン依存や `sequential` 修飾子等）を仕様として明文化する。

### 5. プロトタイプ複製契約（`contract Clonable` / `:clone`）の検討
- クラス継承や参照チェーン（`__proto__`）を持ち込まず、既存のメモリバウンダリーを雛形として値コピー複製＋フィールド上書きで新バウンダリーを生成する機能の検討：
  - `Serializable` / `Freezable` と同じく **`public contract Clonable { func clone; }`** として標準契約化。
  - 全オブジェクトがデフォルトで組み込み `:clone` を持ちつつ、個別オブジェクト内で `func clone` をオーバーライド（例：ID 再採番・機密フィールド除外）できるようにする。
  - 既存の `:serialize` / `:restore` とモジュール内 `func` 引き継ぎの統合方法を含めて検討。

---

## v0.3.0 以降の展望
- LLVM JIT（`inkwell`）の数値・ループ最適化の本格化
- Dapr ブリッジプラグイン（`muton-plugin-dapr`）によるクラウド・Kubernetes 向け分散メッシュ拡張
- `muton.memmap` など低レイテンシ OS ネイティブライブラリの追加

> Dapr 移行、オブジェクトのネットワーク間連携、ネットワーク間セキュリティの詳細な検討論点は [future-considerations.md](future-considerations.md) を参照してください。

# muton コーディングルール (`docs/coding-style.md`)

> **制作者ポリシー（must ではなく推奨です）**
> **「Shift ボタンを押すのが面倒臭いあなたのために」**
>
> このルールは強制（must）ではなく、`muton` 制作者側が「こう書くと気持ちいい（気がする）」という基準でまとめた**ゆるい推奨ポリシー**です。
> **その場の気分やプロジェクトのノリに合わせて、自由に改変して使ってください。**
> ただし、`AmbiguousMessage` や `ContractViolation` で処理系に止められたときだけは、素直に従ってあげてください。

---

## 1. 推奨する命名規則（似非 C++ スタイル・must ではありません）

普段よく打つメッセージ名や変数名は、**Shift ボタンを押すのが面倒臭いあなたのために**小文字ベース（`snake_case`）を推奨しています。定数だけは「うっかり触るな」の主張として全大文字にしています。

| 対象 | スタイル | 例 |
| :--- | :--- | :--- |
| **オブジェクト空間（`warding` `unwarded` ）** | `snake_case`（小文字） | `user`, `shared_room`, `my.programs.memory.space` |
| **メッセージ / `func` 名** | `snake_case`（小文字） | `to_json`, `load_json`, `is_frozen`, `replace_re` |
| **変数・引数名** | `snake_case`（小文字） | `raw_log`, `api_key`, `user_count` |
| **ライブラリ・名前空間パス** | `snake_case`（`.` 区切り） | `muton.collection`, `muton.str`, `ext.curl` |
| **`contract` 名（契約）** | `PascalCase`（明確に識別） | `Dictionary`, `Serializable`, `Freezable`, `Countable` |
| **定数（`const` / 数学定数）** | `SCREAMING_SNAKE_CASE`（全大文字） | `const MAX_RETRY = 3;`, `muton.math:PI` |

### ファイル拡張子
- スクリプトおよび標準ライブラリのファイル拡張子は **`.mtn`** を使用します。

---

## 2. muton らしい書き味の指針

### オブジェクトをそのまま辞書として使う
`muton` にはリファレンスも JSON リテラルもありません。オブジェクト空間自体が辞書です。
- 動的キー操作には `import muton.collection;` と `Obj[key]` を使う。
- JSON との変換が必要になったら `import muton.json;` の `:to_json` / `:load_json` を使う。

### ネストより `>>` パイプラインを優先する
変換が 2 段以上続くなら、関数呼び出しを入れ子にせず `>>` で左から右へ流すと読みやすくなります：

```muton
// Good
var users = raw_log
    >> muton.str:trim
    >> muton.str:replace_re("user_\\d+:\\s*", "")
    >> muton.str:split_re("\\s*,\\s*")
    >> muton.str:join(" & ")
    >> muton.str:upper;
```

### エラーは「投げない」、転んでロールバックする
- `muton` に `throw` はありません。
- 失敗し得る I/O や外部通信は `try { ... } recover (err) { ... }`、`retry(N)`、または `>> recover (err) { return fallback; }` で囲み、失敗時のクリーンなロールバックに任せます。
- ロールバックが戻すのはエンジン内の変更だけで、ファイル出力・通信・`stdout` は取り消されません（[ADR-019](design-decisions.md#adr-019-ロールバックはエンジン内の未確定変更だけを戻し外部-io-は取り消さない)）。失敗時に残ると困る書き込みは、検証を `try` の中で済ませてから外で行います。

### `const` と `Freezable` を使い分ける
- **一生変わらない値**: `const`（解除不可）。
- **普段は誤変更を防ぎつつ、設定リロード時などだけ更新したいオブジェクト**: `:freeze` / `:unfreeze` / `:is_frozen`（`Freezable` 契約）。

### 名前が衝突したら `.` で明示修飾する
複数ライブラリの同名 `func<T>` で `AmbiguousMessage` が出た場合や、`public shared` 上のメッセージを呼ぶ場合は、`.` 区切りで素直に明示指定します：

```muton
user:muton.serializable.to_text;
item:pkg.alpha.tag;
```

### 並行ロックはデフォルト（`warding`）を信じる
- 最初から細かく `unwarded` を書きすぎず、デフォルトの境界ロック（`warding`）で安全に動かすのが基本です（「遅いけど、楽しい」「よく止まる、すぐ直る」）。
- 読み取りも含めた排他が必要な変数にだけ、宣言で `strict` を付けます（`strict var stock = 10;`）。ブロックには付けません。

---

## 3. フォーマットの目安（お好みで調整してください）

- **インデント**: スペース 4 つ（タブ派の方は気分で変えてください）。
- **大きな数値**: `_` 区切りを活用する（例：`1_000_000`, `0x_FF_8B_52_16`）。
- **型ヒント**: 普段は推論に任せて手抜きしつつ、境界や契約で厳密にしたいときだけ `var count : integer = 0;` と書く。
- **おやつ**: 300 円まで（バナナはおやつに含みません）。

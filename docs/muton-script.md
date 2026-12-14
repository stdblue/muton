# muton script 仕様書（言語仕様）

**muton script** は、マルチスレッド実行環境 `mutonse` 上のオブジェクトを操作するための動的型付けスクリプト言語です。  
設計スローガン：**「Perl を越える厳格な手抜き言語」**  
正式な字句・構文規則は [grammar.ebnf](grammar.ebnf) を参照してください。

---

## 1. 基本構造と名前空間

- **トップレベル実行可能なスクリプト形式**（ファイル拡張子: `.mtn`、文末は `;`）。
- **オブジェクト ＝ 名前空間 ＝ メモリバウンダリー**。
- `import` はドット区切りの完全修飾パスで指定する。
- C++ 風の演算子（`<<` 等）およびコメント（`//`, `/* ... */`, `/** ... */`, `/-- ... --/`）をサポート。

```mutons
/** Sample script Hello world */
import muton.io.console;

stdout << "Hello, World!" << endl;
```

```mutons
// echo コマンド例
import muton.stdio;
loop { stdout << stdin; }
```

```mutons
// デフォルト（省略形 / `warding`）: オブジェクト（バウンダリー）単位ロック
my.programs.memory.space
{
    var count = 0;
}

// `unwarded`: 変数毎の個別ロック
unwarded fast.pool
{
    var a = 0;
    var b = 0;
}
```

### 1.1 ファイルヘッダディレクティブ（`//! muton:...`）

スクリプトファイルの**先頭**（空行・1 行目の `#!` シバンを除くコード本体開始前）に `//! muton:<key> <value>` 形式でファイル属性を宣言できます。コード本体が始まった後に現れる `//!` は通常の行コメントとして無視されます。

```mutons
//! muton:version 0.1.0
//! muton:encoding utf-8
//! muton:boundary my.app.name

var count = 0;
stdout << count;
```

| ディレクティブ | 意味 | 備考 |
| :--- | :--- | :--- |
| `//! muton:version <MAJOR.MINOR.PATCH>` | スクリプトが要求する muton エンジンバージョン | 実行中の `mutonse` とメジャーバージョンが異なる、または要求バージョンの方が新しい場合は実行前に `VersionMismatch` で Fail-Fast します |
| `//! muton:encoding <enc>`（別名: `codepage`） | ソースファイルの文字エンコーディング | `utf-8`（既定・BOM 自動除去）、`ascii`、`latin1`（`iso-8859-1`）をサポート。未対応エンコーディングは Fail-Fast します |
| `//! muton:boundary <dotted.name>` | スクリプトファイル自身のメモリバウンダリー名 | 省略時は匿名 `script_<n>`。指定するとトップレベル変数が `mutonse.<engine_id>.<boundary>.<var>` に配置されます |

未知の `//! muton:*` ディレクティブや不正なバウンダリー名は構文解析前にエラー（Fail-Fast）となります。

> [!NOTE]
> **ver. 0.x 系は破壊的な変更を含むため、常に最新バージョンの `muton` / `mutonse` をご利用ください。** `//! muton:version` は将来の互換性管理・早期検知のための仕組みですが、0.x の間は最新バージョンへの追従を前提としています。

---

## 2. リテラル・字句仕様

### 2.1 整数リテラルと `_`（アンダースコア）書式整理
- 数値中の `_` は書式整理用として無視され、値には影響しない。
- 各基数でプレフィックス直後の `_` を許容するが、**有効な数字が 1 桁以上存在すること**を必須とする。

| 種類 | EBNF 規則 | 有効例 | エラー例 |
| :--- | :--- | :--- | :--- |
| 10 進数 | `'0' \| [1-9] ( [0-9] \| '_' )*` | `0`, `12321`, `12_321`, `1_2345` | — |
| 8 進数 | `'0' '_'* [0-7] ( [0-7] \| '_' )*` | `037`, `0_3`, `051_272` | `0_`, `08` |
| 16 進数 | `( "0x" \| "0X" ) '_'* [0-9a-fA-F] ( [0-9a-fA-F] \| '_' )*` | `0x5b`, `0X5B`, `0x_3`, `0x_FF_8B` | `0x`, `0x_` |

---

## 3. 変数宣言とスコープ規則

- **`var` 宣言**: 現在のブロック（メモリバウンダリー）上に新しい変数を作成する。
  - トップレベルの一時変数は `mutonse.<engine_id>.<anonymous_script_GUID>.<var>` として生成され、スクリプト実行後に解放される。
  - ブロック内で `var` 宣言した変数は `...<anonymous_object_id>.<var>` としてそのブロック固有の変数となる。
  - 変数宣言（`var` / `const` / `define`）の初期化演算子は **`=` のみ** とし、ストリーム演算子（`<<` / `>>`）は宣言構文には適用されない（例: `var buff = stdin;` は可、`var buff << stdin;` は構文エラー）。
- **外部参照の自動収集**: ブロック内で `var` 宣言されていない識別子・`import` 解決済みシンボル・完全修飾パスは、外側スコープや外部名前空間の既存オブジェクトを参照するものとみなし、コンパイラが自動的に `[in]`（書き込みがあれば `[out]` も）として収集する。

### 3.1 ストリーム演算子（`<<` / `>>`）の対象

| 演算子 | 役割 | 対象（有効な受け手） | 備考 |
| :--- | :--- | :--- | :--- |
| **`<<`**（出力ストリーム） | 右辺の値を左辺ストリームへ出力 | **`stdout`**、**`stderr`**、**`out`**（`func` 内戻り値ストリーム）、および **`Streamable` オブジェクト**（`func write` を持つオブジェクト空間） | 一般変数（整数）に対する `<<` はビット左シフト演算子として評価される。変数宣言（`var x << ...`）には使用不可 |
| **`>>`**（順方向パイプライン） | 左辺の評価結果を右辺へ流し込む | **`stdout`**、**`stderr`**、**`out`**、**`Streamable` オブジェクト**（`target:write(val)` へ転送）、**メッセージ呼び出し**（`target:msg(args...)`）、**独立 `func`**、**`recover` ブロック** | それ以外の右辺に対する `>>` は整数のビット右シフト演算子として評価される |

```mutons
import muton.streamable;

logger {
    var buf = "";
    func write(v) {
        buf = buf + (string)v;
    }
}

logger << "hello" << " " << "world";
"!" >> logger >> stdout;
```

---

## 4. 型システム

- **Julia 方式の動的型付け**:
  - プリミティブ型キーワード: `integer`（整数）, `float`（浮動小数点数）, `string`（文字列）, `bool`（真偽値）, `array`（配列）, `accessor`
  - 通常は `var i = 0;` のように型を省略し、コンパイラが型推論を行って IR に `: integer` / `: float` 等を付与する。
  - コード中に `var i : integer = 0;` / `var ratio : float = 1.5;` のようにオプショナルな型サジェスチョンとして明示記載することも可能。

---

## 5. ブロック修飾子と制御構文

### 5.1 繰り返し処理（`loop` と糖衣構文）
- 厳密なコア構文（実体）はオブジェクト修飾子 `loop` とし、初期化部（`define`）・継続条件部（`condition`）もすべて `{ ... }` 内に収めます：
  ```mutons
  loop {
      define var i = 0;
      condition i < 10;
      i += 1;
  }
  ```
- **`define` の意味論**:
  - ループバウンダリーに対して **開始前に 1 回だけ実行される初期化処理** です（`loop` ブロック内のどこに記述しても、ループ突入前に 1 回だけ評価されます）。
  - 通常の `var` を `loop` 内に記述した場合は、反復ごとに初期化されます。
- **`condition <expr>;` の意味論**:
  - ループ内の **任意の位置にいくつでも（複数回）記述可能** です。
  - 実行がその `condition` 文に到達したタイミングで `<expr>` を評価し、**`false` であれば即座にループを終了（`break`）** します（`true` の間ループを継続）。
  - 先頭に置けば前判定（`while` 相当）、末尾に置けば後判定（`do-while` 相当）、途中や複数箇所に置けば処理途中の継続ガード（loop-and-a-half パターン）を自然に記述できます：
    ```mutons
    loop {
        define var i = 0;
        condition i < 10;      // 先頭ガード
        i += 1;
        condition i != 5;      // 途中ガード（5 に到達したら即終了）
        stdout << i << ",";
    }
    ```
- 親しみやすさのため `while` / `for` / `foreach` / `do-while` を糖衣構文として提供し、パーサ／脱糖フェーズで実体である `loop` ブロックへ展開します。

### 5.2 並行・隔離修飾子
- **`strict`**: ブロック処理完了まで、対象バウンダリーの Read / Write / 参照すべてを排他ロックする。
- **`warding` / `unwarded`**: バウンダリー宣言およびブロックのロック粒度を制御する修飾子（同時指定は構文エラー）。
  - `warding`（デフォルト）: 親メモリバウンダリー単位のロック。`unwarded` バウンダリーの変数を操作するブロックで明示的に `warding` を指定して境界ロックへ上書きすることも可能。
  - `unwarded`: 親バウンダリーロックを解除し、変数毎の個別ロックに切り替える。

### 5.3 公開レベル
- **`private`**（デフォルト）: ローカル限定。他の `mutonse`（gRPC 経由）からは不可視・アクセス不可。
- **`protected`**: 既存データへのリモートアクセス（Read / Write）を公開するが、**リモートからのオブジェクト拡張（新規 `var` 追加）は禁止**する。
- **`public`**: 既存データへのリモートアクセスに加え、**リモートからのオブジェクト拡張（`var mutonse.<id>.<ns>.<name> = ...;`）も許可**する（他ノードからは所有者プレフィックス `mutonse.<owner_id>.*` 付きでマウント）。
- **`public share`**: 複数 `mutonse` ノード間で**統合共有名前空間**を宣言する（例：`public share SharedRoom { var count = 0; }`）。接続ノード間で `mutonse.<id>.` プレフィックスを付けず直接 `SharedRoom.*` として双方向同期される。
- **不変性（`const` と `contract Freezable`）**:
  - `const var X = 10;` / `const Defaults { ... }` は**解除不可の永続定数**（書き換え・削除・`:unfreeze` はすべて Fail-Fast）。
  - 可変オブジェクトは標準ライブラリ `std/muton/freezable.mtn`（`public contract Freezable { func freeze; func unfreeze; func is_frozen; }`）および組み込み `:freeze` / `:unfreeze` / `:is_frozen` により動的に書き込み保護・解除でき、凍結状態も Object Graph（Undo / `try / recover`）で管理される。
### 5.4 メッセージングと `func`（ファンクタ）
- 任意のメモリ空間（オブジェクト）に対し `<target>:<func_name>` / `<target>:<func_name>(args...)` でメッセージ送信できる。
- **`func` 定義の 2 形態と名前解決（内→外の 2 段階解決）**:
  1. **バウンダリー内定義（固有メソッド）**: `SampleA { var num = 0; func Count { out << num; } }` — `SampleA` 内の `private` 変数にもアクセス可能。
  2. **独立定義（汎用・ライブラリ拡張の主軸）**: `func Count<T> { out << T.count; }` — 元のオブジェクトを拡張せずに適用でき、`protected` なリモートオブジェクト（`mutonse.<id>.SampleB:Count`）にもそのまま使える。
- **出力ストリーム `out << expr;`**: `func` 内で `out << ...;` に流した値がメッセージ式の評価結果となる（`stdout << SampleA:Count;` のようにストリーム連携可能）。
- **推奨コーディングスタイル（must ではなく推奨。詳細は [coding-style.md](coding-style.md)）**:
  - **オブジェクト空間・変数・メッセージ / `func` 名**: 小文字スネークケース（`snake_case`、例: `user`, `shared_room`, `to_json`, `is_frozen`）。
  - **`contract` 名**: パスカルケース（`PascalCase`、例: `Serializable`, `Dictionary`, `Freezable`）。
  - **定数（`const` / 数学定数）**: 大文字スネークケース（`SCREAMING_SNAKE_CASE`、例: `const var MAX_RETRY = 3;`, `muton.math:PI`）。
- **メッセージ名前解決ルール（包含階層 L1 → L5 と明示修飾）**:
  - 短縮呼び出し `target:selector(args...)` はローカルの包含階層を内から外へ探索する（**`public share` や結合メッシュへの暗黙ネットワーク探索は行わない**）：
    1. **L1（対象オブジェクト固有）**: `target` 自身のモジュール内 `func` / 固有 Rust ネイティブ / 固有 Wasm / 固有 gRPC プラグイン
    2. **L2 / L3（現在ブロック・現在スクリプト）**: 現在のスクリプトファイル／REPL 内で定義された独立 `func<T>`
    3. **L4（`import` ライブラリ）**: `import` された独立 `func<T>`（`.mtn` / ネイティブ / Wasm / gRPC は対等）。**複数の兄弟ライブラリに同名定義がある場合は後勝ちせず `AmbiguousMessage` で即停止（Fail-Fast）**
    4. **L5（全オブジェクト共通プリミティブ）**: `:ls`, `:count`, `:keys`, `:delete`, `:serialize`, `:restore`, `:freeze`, `:unfreeze`, `:is_frozen` 等
  - **明示修飾呼び出し `target:namespace.selector(args...)`**（例：`User:muton.serializable.to_text`, `Item:pkg.alpha.tag`）: 階層探索をバイパスして指定バウンダリーの関数を直接呼び出す（兄弟衝突の解消・L1 バイパス・`public share` の明示コールに使用）。
- **構造的契約（`contract`）**: `contract Countable { var count : integer; }` のように必須フィールド（＋型）や必須 `func` を宣言し、`func read<T : Countable> { ... }` と制約を付けられる。対象オブジェクトが契約を満たさない場合は本体実行前に即座に停止する。

### 5.5 トランザクショナル動的エラー回復（`try` / `retry` / `recover`）
- `muton` は `throw exception` による大域ジャンプを持たない。通常スクリプト実行（非 REPL）において**唯一発生する自動ロールバック機構**であり、エラー発生時は必ず**ブロック実行前のクリーンな状態へロールバック**した上で、回復修飾子が付与されている場合のみ `recover` ブロックを実行する：
  1. `try { ... } recover (err) { ... }` — 失敗時に途中変更をすべてロールバックし、`err`（`err.message`, `err.attempts`）を受け取って回復処理を実行。
  2. `retry(N) { ... } [recover (err) { ... }]` — 各失敗ごとに実行前状態へロールバックして最大 `N` 回まで再試行。全試行失敗時は `recover`（省略時は Fail-Fast 停止）。
  3. `expr >> ... >> recover (err) { ... }` — パイプライン途中での失敗をロールバックし、`out << ...;` でフォールバック値を返す。

---

## 6. ブロック IR への変換仕様

コンパイラはスクリプトを処理機単位のブロック IR へ変換し、`mutonse` へ引き渡す。

```text
{
    init {
        // var 宣言（新規作成）および [in]（外部参照）
    }
    before_loop_condition ( ... );
    body {
        // 実行本体
    }
    after_loop_condition ( ... );
    finish {
        // [out]（外部出力・アタッチ）
    }
}
```

---

## 7. UML オブジェクト図生成

スクリプト構文および Block IR から、以下の UML 図を **Mermaid** / **PlantUML** 形式で出力する機能を言語ツールチェインとして提供する：

1. **オブジェクト図**（MVP）: `module`（メモリバウンダリー）、`var`（型サジェスチョン・`public` 可視性）、および `import`・外部参照の依存矢印（`..>`）を可視化。
2. **シーケンス図**（MVP）: 各ブロック（処理機）とメモリバウンダリー間の `[in]` 収集・ロック（`warding` / `strict`）・`[out]` アタッチの流れを時系列で可視化。
3. **並列依存 DAG / アクティビティ図**（MVP）: ブロック間の Promise 依存関係（`[out]` → `[in]` 等）と、並列実行可能なブロックの分岐・合流を可視化。
4. **コンポーネント図 / 配置図**（将来: フェーズ 4 以降）: 複数 `mutonse` 間の gRPC 接続と `public` 名前空間によるオブジェクトメッシュ構成を可視化。

# muton script 仕様書（言語仕様）

**muton script** は、マルチスレッド実行環境 `mutonse` 上のオブジェクトを操作するための動的型付けスクリプト言語です。  
設計スローガン：**「Perl を越える厳格な手抜き言語」**  
正式な字句・構文規則は [grammar.ebnf](grammar.ebnf) を参照してください。

---

## 1. 基本構造と名前空間

- **トップレベル実行可能なスクリプト形式**（ファイル拡張子: `.mtn`、文末は `;`）。
- **オブジェクト ＝ 名前空間 ＝ メモリバウンダリー**。
- `import` はドット区切りの完全修飾パスで指定する。`import` はファイル直下にだけ書け、バウンダリー宣言・`func`・制御文のブロックの中では構文エラーになる。`use ... as`（別名）はどこでも書ける（[ADR-003](design-decisions.md)、2026-12-19 改訂）。
  - `import` の対象は静的に決まり、動的なライブラリサーチは禁止する。検証は実行前にまとめて行う。ファイル直下のどの位置にも書け、書いた位置はロードのタイミングだけを決める（実行がその位置に達したときにロードする）。重いライブラリのロードを必要になるまで遅らせたいときに使う。
- `import` の対象はライブラリ・プラグイン拡張に限る。別の `.mtn` スクリプトを取り込むときは `warding <name> "<path>";` / `unwarded <name> "<path>";` と書く（[ADR-015](design-decisions.md) 5 章、v0.2.0）。ファイルパス指定の `import "<path>"` は廃止した。
  - 粒度（`warding` / `unwarded`）は省略できない。取り込まれるファイルのヘッダーと食い違うときは取り込む側の指定を優先し、警告を出す。契約と公開修飾子は付けない。
  - 取り込みはメモリへの展開、すなわち実行であり、取り込んだスクリプトのトップレベル文は `<name>` の名前空間で実行される。ファイル側の `//! muton:boundary` の名前では配置も参照もされない。
  - 書いた位置の 1 文として実行し、`<name>` に触れる後続のブロックは完了を待つ。構文と名前は実行前にまとめて検証し、問題があれば実行を始めずに停止する。
  - 同じファイルを同じ `<name>` で取り込むと 2 回目は何もしない。別の `<name>` なら別の名前空間でもう一度実行する。
  - 動的なロード（条件によって取り込むかどうかを変える）がありうるため、文を書けるところならどこでも書ける（`func` 本体や `if` などのブロックの中を含む）。パスは文字列リテラルだけで、通らない分岐の取り込みも実行前に検証する。取り込みを通らずに `<name>` に触ると実行時エラー、同じ `<name>` に別のパスを取り込むと Fail-Fast（ADR-015 5.6）。`func` の中で短い名前（`warding cache "lib.mtn";`）で取り込んだ空間は、`var` と同じく自動変数で、呼び出しが終わると解放され、呼ぶたびに取り込み直す。親バウンダリーまで含めた明示的な名前（`warding app.cache "lib.mtn";`）を書いた場合に限り、そのバウンダリーに結合して残り、同じパス・同じ名前の 2 回目は何もしない（1 回ロードして何度も使う書き方）。`if` やループのブロックの中の短い名前も、そのブロックの自動変数になる（ループなら反復ごとに取り込み直す）。明示した親バウンダリーが無ければ名前解決のエラー、結合は親への書き込みとしてロックし、自動変数の空間は外へ持ち出せない。
- C++ 風の演算子（`<<` 等）およびコメント（`//`, `/* ... */`, `/** ... */`）をサポート。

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

スクリプトファイルの**先頭**（空行・1 行目の `#!` シバンを除くコード本体開始前）に `//! muton:<key> <value>` 形式でファイル属性を宣言できます。値を取らないフラグ（`//! muton:warding` / `//! muton:unwarded`）は `//! muton:<key>` だけで書きます。コード本体が始まった後に現れる `//!` は通常の行コメントとして無視されます。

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
| `//! muton:warding` / `//! muton:unwarded`（値なし） | ファイルバウンダリー自身のロック粒度 | 省略時は `warding`（親バウンダリー全体を一体として保護し、トップレベル変数に触れるブロックはソース順に実行）。`unwarded` を指定すると、バウンダリー宣言の `unwarded name { }` と同じく変数ごとのロックになり、別々のトップレベル変数だけに触れるブロックは並列に実行できる（[mutonse.md 4.2](mutonse.md)）。両方を指定すると Fail-Fast。スクリプトとして取り込まれたときは取り込む側の構文の指定が優先され、食い違う場合は警告を出す（[ADR-015](design-decisions.md) 5 章で再検討中）。同じ `//! muton:boundary` を共有するファイル同士で指定が食い違う場合は、後から読み込んだスクリプトの読み込み時にエラーとする |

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
| 2 進数 | `( "0b" \| "0B" ) '_'* [01] ( [01] \| '_' )*` | `0b1010`, `0B_1111_0000`, `0b_1` | `0b`, `0b_`, `0b102` |
| 8 進数 | `'0' '_'* [0-7] ( [0-7] \| '_' )*` | `037`, `0_3`, `051_272` | `0_`, `08` |
| 16 進数 | `( "0x" \| "0X" ) '_'* [0-9a-fA-F] ( [0-9a-fA-F] \| '_' )*` | `0x5b`, `0X5B`, `0x_3`, `0x_FF_8B` | `0x`, `0x_` |

---

## 3. 変数宣言とスコープ規則

- **`var` 宣言**: 現在のブロック（メモリバウンダリー）上に新しい変数を作成する。
  - ブロック内で `var` 宣言した変数は `...<anonymous_object_id>.<var>` としてそのブロック固有の変数となる。
  - **非 `null` 保証と初期化必須（[ADR-011](design-decisions.md)）**: 言語コアには `null` リテラル・`null` 型・Nullable 注釈（`T?`）・`?.` 演算子が存在しない。プリミティブ型は `integer`, `float`, `string`, `bool`, `array` と `byte`（`v0.4.1`、4.3）に限られ、`var` / `const` / `define` の変数宣言では常に `= <初期値>` の指定が必須となる。代入は変数を宣言しないため、宣言されていない名前への `var` なし代入（`y = 3;`）は `name.undefined` で停止する（`v0.2.1`、ADR-020 4-3）。また、値を返さない `func` の戻り値を変数代入や式評価に使用すると Fail-Fast となる。
  - 変数宣言（`var` / `const` / `define`）の初期化演算子は **`=` のみ** とし、ストリーム演算子（`<<` / `>>`）は宣言構文には適用されない（例: `var buff = stdin;` は可、`var buff << stdin;` は構文エラー）。
- **外部参照の自動収集**: ブロック内で `var` 宣言されていない識別子・`import` 解決済みシンボル・完全修飾パスは、外側スコープや外部名前空間の既存オブジェクトを参照するものとみなし、コンパイラが自動的に `[in]`（書き込みがあれば `[out]` も）として収集する。

- **入れ子の上限（`v0.3.2`）**: `{}`・括弧・配列リテラルの入れ子は 200 段、1 つの式でつなげる演算子・メッセージ（`+`、`<<`、`>>`、`:msg` など）は 1,000 個まで。超えると構文エラーになる。実行中に作る配列の入れ子は 1,000 段までで、超えると `value.too_deep`。いずれも、深い入れ子でスタックを使い切って処理系ごと落ちるのを防ぐための上限。
- **バウンダリー宣言の中の式と文（[ADR-022](design-decisions.md)、`v0.2.4`）**: ファイルがファイルバウンダリーの中に書かれた文の並びであるのと同じく、バウンダリー宣言 `name { ... }` の中に書いた文と `var` / `const` の初期値の式も実行する。中身は宣言を書いた位置の 1 セルとして、ファイルのほかの文とソース順の依存関係に従って実行し、ロックはそのバウンダリーへの書き込みとして取る。独立したバウンダリーの宣言どうしは並列に実行できる。短い名前はそのバウンダリーのメンバーから探す。開き直し（`a { x = 5; }`）も同じ。入れ子の宣言の中身は親の文より先に実行する。`const` のメンバーと `const` バウンダリーは、宣言のセルが終わった時点で書き換え不可になる。同じファイルの中で宣言より前の文がそのバウンダリーに触れると、初期値がリテラルでも実行前に `name.undefined` で止まる（ADR-022 2.6、`v0.2.4` の破壊的変更）。

```mutons
var base = 10;
app {
    var port = base * 8;          // 80（v0.2.3 までは黙って 0 だった）
    var hosts = [];
    for (var i = 0; i < 2; i += 1) { hosts:push("h" + i:string); }
    if (port < 1024) { port += 8000; }
}
stdout << app.port << " " << app.hosts << endl;   // 8080 [h0, h1]
```

#### 名前の配置と解決順（変数・バウンダリー名）

- **配置規則（ファイルバウンダリーと公開レベルの特別扱い）**: `.mtn` ファイル 1 つは 1 つのメモリバウンダリー（ファイルバウンダリー）である（[ADR-015](design-decisions.md)）。
  - **`private` なトップレベル変数・`const`・バウンダリー（ドット付き含む）**: 既存の名前スコープ解決順に解決し、見つからない場合はそのファイルバウンダリーの下に置かれる。
    - 例: `//! muton:boundary` を省略した 1 本目のスクリプト（`run_source`）で `var bonus = 1;` と `bank { var balance = 0; }` を宣言すると、`mutonse.<engine_id>.script_1.bonus` と `mutonse.<engine_id>.script_1.bank.balance` になる。
    - ファイル実行（`run_file`）で `//! muton:boundary` を省略した場合のデフォルト `<script_id>` は、ファイル名（拡張子抜き）から禁則文字を除いた識別子セーフな名前とする。
  - **`public` / `protected` バウンダリー**: スクリプトエンジン配下 `mutonse.<engine_id>.<name>` に配置する（特別扱い）。
  - **`public shared` バウンダリー**: クラスタ直下 `<name>`（`mutonse.<engine_id>.` プレフィックスなし）に配置する（特別扱い）。
- **複数ファイルで共通のメモリ空間を使う場合**: 複数の `.mtn` ファイルで 1 つのメモリ空間を共有するときは、各ファイルで同じ `//! muton:boundary <dotted.name>` を指定する。それらのファイルの `private` なトップレベル変数とバウンダリーは、すべて `mutonse.<engine_id>.<dotted.name>` の下に置かれる。
  - 共通のメモリ空間の中で名前が衝突した場合（既に読み込まれたファイルが定義した `var`・`const`・バウンダリー・トップレベル独立 `func`・`contract` と同じ名前を、後から読み込むファイルが定義した場合）は、**後から読み込んだスクリプトの読み込み時にエラー（Fail-Fast）**とし、そのスクリプトは実行しない。衝突は値の上書きや統合では解決しない。
  - **同じファイルの再読み込みは衝突として扱わない**: 正規化ファイルパス（canonical path）が一致する場合は自分自身が定義した名前との一致であり、衝突エラーにしない。パスなしの `run_source` 同士は毎回別ファイルとして衝突チェック対象とする。スクリプトの取り込み（`warding` / `unwarded <name> "<path>";`）では、同じファイルを同じ `<name>` で取り込んだら 2 回目は何もせず、別の `<name>` なら別の名前空間でもう一度実行する（[ADR-015](design-decisions.md) 5.4）。
  - 共通のメモリ空間を指定していないファイル同士（匿名の `script_<n>` 同士）は別のメモリ空間なので、同名の定義は衝突にならない。

```mutons
// a.mtn
//! muton:boundary my.app
var bonus = 1;
bank { var balance = 0; }
```

```mutons
// b.mtn（a.mtn の後に読み込む）
//! muton:boundary my.app
var rate = 5;          // 可: my.app.rate として追加される
var bonus = 1000;      // 読み込み時エラー: my.app.bonus は a.mtn で定義済み
```

- **短い名前の解決順**: 完全修飾されていない識別子（変数名・バウンダリー名）は、次の順に内側から探し、最初に見つかったものに解決する。
  1. **現在のバウンダリー**: 現在のブロック・`func` の仮引数と局所変数、バウンダリー内 `func` ではそのバウンダリー自身のメンバー
  2. **ファイルバウンダリー**: その記述を含むファイルのトップレベル変数・バウンダリー（同じ `//! muton:boundary` で共有しているものを含む）
  3. **ローカルバウンダリー**: 同じエンジン（`mutonse.<engine_id>`）直下の名前（`public` / `protected` および REPL で宣言した変数 `mutonse.<engine_id>.repl.<var>`）。**`//! muton:boundary` を共有していない別ファイルバウンダリー配下の変数・バウンダリーは、名前空間が異なるためこの段階でも暗黙には探さない。**
  - 他ノードからマウントしたリモートコピー（`mutonse.<other_id>.*`）と `public shared` 名前空間も暗黙には探さない（参照するときは完全修飾名か `use ... as` を使う）。
  - **未定義エラー時のサジェスチョン**: 別ファイルバウンダリーに同名の変数・バウンダリーが存在する場合、未定義エラー（または衝突・曖昧エラー）の `err.hint` に完全修飾名の候補を提示する（例: `did you mean 'mutonse.local.script_1.bank'?`）。
- **`func` の自由変数は定義位置から解決する（静的スコープ）**: `func` 本体の自由変数は、`func` を定義した位置を起点に上の順序で解決する。呼び出し元のスクリプト・ブロック、外部からのメッセージ（メッシュ・MCP 経由を含む）といった呼び出し側の文脈によって解決先は変わらない。呼び出し元ブロックの局所変数は `func` 本体から見えない。

```mutons
// script_1（1 本目）
var bonus = 1;
bank {
    var balance = 0;
    func deposit(n) { balance += n + bonus; }   // bonus は script_1.bonus に解決（定義位置から）
}
```

```mutons
// script_2（2 本目、同じエンジン・別名前空間）
bank:deposit(1);                          // エラー: 未定義。err.hint に mutonse.local.script_1.bank を提案
mutonse.local.script_1.bank:deposit(1);   // 可: bonus は定義元の script_1.bonus を参照し balance == 2
```

メッセージ（`func`）名の解決順 L1〜L5 は 5.4 を参照。L1〜L5 はセレクター名の解決であり、本節はメッセージの宛先や変数として使う名前の解決である。

### 3.1 ストリーム（`<<`）・パイプライン（`>>`）・ビットシフト（`<<<` / `>>>`）

ストリーム出力（`<<`）と順方向パイプライン（`>>`）は、比較・論理演算子よりも低い優先順位に独立配置されており、整数ビットシフト演算子（`<<<` / `>>>`、`<<<=` / `>>>=`）とは完全に分離されています。これにより、動的型付けに伴う「値によって演算子の意味が切り替わる曖昧さ」や、C++ 風ストリーム出力における比較式との優先順位衝突を排除しています。

| 演算子 | 結合 | 役割 | 評価結果・備考 |
| :--- | :--- | :--- | :--- |
| **`<<`**（ストリーム出力） | 左 | 右辺の値を左辺ストリームへ出力（`stdout`、`stderr`、`Streamable` オブジェクト） | `stream:write(val)` を実行し、**左辺ストリーム自身を返す**（`logger << "a" << "b"` の連鎖に対応）。変数宣言（`var x << ...`）には使用不可 |
| **`>>`**（順方向パイプライン） | 左 | 左辺の評価結果 `val` を右辺へ流し込む | 右辺の形式に応じた変換・転送結果を返す。`Streamable` オブジェクトの場合は `target:write(val)` を実行した上で **入力値 `val` をそのまま素通し（tee/tap）** する |
| **`<<<` / `>>>`**（ビットシフト） | 左 | 整数ビット左・右シフト（複合代入 `<<<=` / `>>>=` 対応） | 比較演算子より高く、四則演算子より低い優先順位 |

#### 演算子優先順位（低い順 → 高い順）

| 優先順位 | 構文規則（EBNF） | 演算子 | 結合 | 役割 |
| :--- | :--- | :--- | :--- | :--- |
| 最低 | `assign_expr` | `=`, `+=`, `-=`, `*=`, `/=`, `%=`, `<<<=`, `>>>=` | 右 | 代入・複合代入 |
| ↓ | `stream_expr` | `<<` | 左 | ストリーム出力（左辺ストリーム自身を返す） |
| ↓ | `or_expr` / `and_expr` | `\|\|`, `&&` | 左 | 論理演算 |
| ↓ | `equality_expr` / `relational_expr` | `==`, `!=`, `<`, `<=`, `>`, `>=` | 左 | 比較演算 |
| ↓ | `pipe_expr` | `>>` | 左 | 順方向パイプライン（右辺の変換・転送結果を返す） |
| ↓ | `shift_expr` | `<<<`, `>>>` | 左 | 整数ビット左・右シフト |
| ↓ | `add_expr` / `mul_expr` | `+`, `-`, `*`, `/`, `%` | 左 | 四則演算 |
| 最高 | `unary_expr` / `postfix_expr` | `+`, `-`, `!`, `.`, `:`, `[]`, `()` | — | 単項・アクセス・メッセージ送信（`:integer` 等）。`~` および `++` / `--` は廃止（[ADR-013](design-decisions.md)） |

#### パイプライン `>>` の右辺バインド規則

| 右辺の形式 | 展開される意味 | 具体例 |
| :--- | :--- | :--- |
| **レシーバなしメッセージ**（`:msg` / `:integer` 等） | `val` をレシーバとしてメッセージ送信 | `"123" >> :integer` → `"123":integer` |
| **モジュール関数・独立 `func`**（`ns:fn(args...)` / `fn(args...)`） | `val` を常に第 1 引数へ自動挿入（プレースホルダ `_` は設けない） | `s >> muton.str:replace("a", "b")` |
| **`Streamable` オブジェクト**（`stdout`, `stderr`, `logger` 等） | `target:write(val)` を実行し、`val` を素通し（tee） | `"!" >> logger >> stdout` |
| **`recover [(err)] { ... }`** | 直前までのチェーンで失敗したらロールバックし、ブロック内の `return` 値を採用 | `... >> :integer >> recover (err) { return 8080; }` |

```mutons
import muton.streamable;

// 1. ビットシフトとストリーム出力の併用（比較式に括弧が不要）
var mask = 1 <<< 4;
stdout << "mask=" << (mask >>> 1) << endl;
stdout << 1 <<< 4 == 16 << endl;          // (stdout << ((1 <<< 4) == 16)) << endl と解釈

// 2. ストリーム出力の中でパイプラインと型変換メッセージを連鎖
stdout << "port=" << muton.env:get("PORT") >> muton.str:trim >> :integer << endl;

// 3. Streamable への出力とパイプライン素通し (tee)
logger {
    var buf = "";
    func write(v) {
        buf = buf + v:string;
    }
}

logger << "hello" << " " << "world";
"!" >> logger >> stdout;
```

---

## 4. 型システムと明示的型変換メッセージ（`:type`）

- **Julia 方式の動的型付け ＋ 暗黙の型変換の完全禁止（Fail-Fast）**:
  - プリミティブ型キーワード: `integer`（整数）, `float`（浮動小数点数）, `string`（文字列）, `bool`（真偽値）, `array`（配列）, `byte`（0〜255 の整数、`v0.4.1`）。バイト列 `byte[]` は `array` の一種（4.3）
  - 通常は `var i = 0;` のように型を省略し、コンパイラが型推論を行って IR に `: integer` / `: float` 等を付与する。
  - **C 風前置キャスト（`(integer)x` / `(string)v` 等）は廃止**し、型変換はすべて明示的なメッセージ送信（`target:integer`, `target:string`, `val >> :integer` 等）に統一する。
  - **暗黙の型変換の禁止と数値昇格の例外**:
  - 変数宣言・引数・契約の `:T` では暗黙の型変換を一切禁止する（`var f:float = 1;` は Fail-Fast）。
  - **四則演算と比較演算**では `integer` と `float` 間の数値昇格を許容する（例: `1 + 1.5 == 2.5`, `1 == 1.0` は `true`, `1 < 1.5` は `true`）。`byte` は、`byte` 同士なら `byte` のまま、ほかの数との間では `integer` として計算する（4.3）。
  - **JSON の復元（`load_json`）だけの特例**として、JSON の整数を `float` と宣言したメンバーに入れられる（[stdlib.md](stdlib.md) の `muton.json`、`v0.3.2`）。
  - **条件式・論理演算（`if` / `while` / `for` / `condition` / `!` / `&&` / `||`）は `bool` 型のみ厳格受理**とし、非 `bool` 値の暗黙 truthy 変換は Fail-Fast とする。`&&` / `||` は短絡評価（左辺で結果が確定した場合は右辺を評価しない）を行う。

### 4.1 `:T` の役割の分離（宣言位置 vs 式位置）

| 出現位置 | 記述例 | 役割・振る舞い |
| :--- | :--- | :--- |
| **宣言位置**（変数・引数・契約） | `var a:integer = expr;` | 厳格な型制約 ＋ 型ヒント。右辺の型が一致しなければ暗黙変換せず Fail-Fast。LLVM JIT の型特化ヒントとしても機能する |
| **式位置**（メッセージ送信） | `var a = "123":integer;` | 明示的な型変換メッセージ。値を対象型へ変換して返す。右辺の変換結果から左辺の型が推論されるため、冗長な型注釈を省ける |

```mutons
// NG: 暗黙の型変換は行わないため Fail-Fast
var a:integer = "123";

// OK: 明示的に型変換メッセージを送る（左辺の型は integer と推論）
var a = "123":integer;

// OK: パイプラインおよび recover との自然な連携
var port = muton.env:get("PORT")
    >> :integer
    >> recover (err) { return 8080; };
```

### 4.2 メッセージ解決と Fail-Fast 基準
- **L1 オーバーライド → L5 プリミティブ**: `:integer`, `:float`, `:string`, `:bool` は全オブジェクト共通プリミティブ（L5）として提供される一方、オブジェクト内に `func string { ... }` などを定義することで、カスタム表現への変換を L1 として自然にオーバーライドできる。
- **変換不能な値は Fail-Fast**: `"abc":integer` のように変換できない値は Fail-Fast とし、`try` / `recover` で捕捉可能。
- **暗黙の整形を行わない**: `" 123 ":integer` のように前後空白を含む文字列を勝手にトリムせずエラーとする（必要な場合は `muton.str:trim >> :integer` と明示する）。
- **文字列から `:bool` への厳密パース**: `"true"` / `"false"` のみ受理し、それ以外の文字列（`"True"`, `" true "`, `"0"`, `""` 等）は Fail-Fast とする。
- **情報欠落を伴う変換は Fail-Fast**: `3.9:integer` のように小数部を含む浮動小数点数から整数への変換は情報欠落を防ぐため Fail-Fast とする（小数部が 0 の `3.0:integer` のみ許容。切り捨て・丸めを行いたい場合は `3.9 >> muton.math:floor >> :integer` / `trunc` / `round` を明示する）。

### 4.3 バイトとバイト列（`byte` / `byte[]` / `array<byte>` / `bytes`、`v0.4.1`）

ファイルや通信の中身のような 8 ビットのデータを扱う型です（経緯と保存・通信の形式は [ADR-028](design-decisions.md)）。

#### 型の名前

| 書き方 | 意味 | 予約語 |
| :--- | :--- | :--- |
| `byte` | 0〜255 の整数 1 つ | 予約語。`var byte = 1;` は構文エラー（メンバー名 `o.byte` は可） |
| `byte[]` | `byte` を並べたバイト列。**正式な表記**で、エラー文などの型名もこれに揃える | — |
| `array<byte>` | `byte[]` と完全に同じ型。型を宣言する場所だけで書ける | — |
| `bytes` | `byte[]` と完全に同じ型の別名 | 予約語ではない。型を書く場所でだけ型名として読み、ほかの場所では普通の名前。`var bytes:bytes = []:bytes;` も書ける |

- `byte` と `byte[]` は別の型。`byte[]` / `array<byte>` / `bytes` は 1 つの型の 3 通りの書き方で、どれで宣言しても混ぜて使える。
- 要素の型を書けるのは `byte` だけ。`integer[]` や `array<integer>` は構文エラーになるので、`array` を使う。`integers` のような別名もない。
- どの書き方も、変数・メンバー・引数・戻り値・契約の型として書ける。
- 変換として書けるのは `x:byte`、`x:byte[]`、`x:bytes`。`x:array<byte>` は比較の `<` と紛らわしいため構文エラーになる。`bytes` は普通の名前でもあるので、`func bytes<T>` を自分で定義した場合の `x:bytes` はその `func` を呼ぶ。`x:byte[]` は必ず変換になる。

#### 作り方（必ず明示して変換する）

```mutons
var code:byte = 1:byte;
var mask = 0xFF:byte;                                  // 16 進・2 進・8 進も同じ
var head:byte[] = [0x89, 0x50, 0x4E, 0x47]:byte[];     // 要素ごとに変換する
var empty:bytes = []:bytes;

var c:byte = 3;            // エラー: 3 は integer（type.mismatch）
var b:byte[] = [1, 2];     // エラー: [1, 2] は普通の array（type.mismatch）
var d = 300:byte;          // 構文エラー: 実行する前に止まる
```

| 変換元 | `:byte` | `:byte[]` / `:bytes` |
| :--- | :--- | :--- |
| `integer` | 0〜255 なら可。外れたら `value.out_of_range` | 不可 |
| `float` | 小数部が 0 で 0〜255 なら可（`3.0:byte`）。小数部があれば `type.mismatch` | 不可 |
| `array` | 不可 | 全要素が `:byte` に変換できれば可。1 つでも失敗すれば全体が失敗し、`element [1]: ...` と位置を示す |
| `string` | 不可。数字なら `"65":integer:byte` | 不可。`muton.bytes:from_utf8` を使う |
| `bool` | 不可 | 不可 |

- **直接書いた整数は実行前に検査する。** `300:byte` と `[1, 300]:byte[]` は構文エラーになり、ファイルは 1 行も実行しない。変数や計算結果は、実行したときに検査する。
- **`:type` は四則演算より先に結び付く。** `a + b:byte` は `a + (b:byte)`。計算の結果を変換するときは `(a + b):byte` と括弧を付ける。`-1:byte` は `-(1:byte)` なのでエラーになる。
- **`byte[]` と `string` は別物。** 文字コードを決めないと変換できないため、必ず関数で変換する。文字（ASCII コード）から `byte` を作る書き方はない。

```mutons
import muton.bytes;
var raw = "あ" >> muton.bytes:from_utf8;     // [227, 129, 130]
var text = raw >> muton.bytes:to_utf8;        // "あ"。UTF-8 として正しくなければ value.invalid_utf8
```

- **戻す変換**: `b:integer`、`b:float`、`b:string`（10 進の文字列）、`b:bool`（0 だけが `false`）。`byte[]` を普通の整数の配列にするには `muton.bytes:to_array`、16 進の文字列にするには `muton.bytes:to_hex`。

#### 演算と比較

| 組み合わせ | 結果 | 例 |
| :--- | :--- | :--- |
| `byte` と `byte` | `byte`。0〜255 を外れたら `math.overflow` で停止 | `200:byte + 50:byte` は `250`。`200:byte + 100:byte` は停止 |
| `byte` と `integer` | `integer` | `200:byte + 100` は `300` |
| `byte` と `float` | `float` | `200:byte + 1.5` は `201.5` |
| 比較（`==` `<` など） | 数として比べる | `65:byte == 65` は `true`。`65:byte == "65"` は `false` |

- 対象は `+` `-` `*` `/` `%` `<<<` `>>>`。切り捨てて続けることはない（`1:byte <<< 8:byte` も停止）。停止は `recover` で受けられる。
- 255 を超えうる計算は `integer` で行い、最後に変換する。

```mutons
var avg = ((a:integer + b) / 2):byte;
c += 1:byte;     // 可。255 のときは math.overflow
c += 1;          // エラー: 結果が integer になり、byte の変数に入らない
```

- 下位 8 ビットだけを残すときは `muton.math:bit_and(n, 0xFF):byte` と書く。
- 条件には使えない（`if (c)` はエラー。`if (c != 0)` と書く）。
- `switch` の対象が `byte` のとき、`case 65:` の整数は 0〜255 の値として比べる。範囲外のラベルは `value.out_of_range`。

#### `byte[]` の操作

| 操作 | 動作 |
| :--- | :--- |
| `b[0]` | 要素を `byte` で返す。範囲外はエラー。添字には `byte` も使える |
| `foreach (var x in b)` | `x` は `byte` |
| `b:len` / `b:count` | バイト数 |
| `b:push(7:byte)` | 末尾に足す。`byte` 以外は `type.mismatch` |
| `b == other` | 要素ごとに比べる。同じ並びの普通の配列とも `true` になる |
| 連結・切り出し | `muton.bytes:concat(a, b)` / `muton.bytes:slice(b, start, end)`。`+` と添字への代入は、普通の配列と同じく無い |

- **`array` との関係**: `byte[]` は `array` を求める場所にそのまま渡せる。渡した先でも `byte[]` のままなので、`byte` 以外は `:push` できない。逆に、普通の `array` は `:byte[]` で変換しないと `byte[]` を求める場所に渡せない。
- `muton.array` の `filter`・`filter_indexed`・`reverse`・`sort` 系は `byte[]` を返す。`map`・`map_indexed`・`enumerate` は普通の `array` を返す。
- 値渡しの規則はほかの型と同じ。`var y = b;` のあとで `y` に足しても `b` は変わらない。
- メモリは 1 要素 1 バイト（普通の `array` は 1 要素 16 バイト）。

#### 表示・保存・通信

- 出力は 10 進の数。`stdout << head;` は `[137, 80, 78, 71]` と表示する。生のバイト列を標準出力へ流す機能はない。
- JSON・TOML・YAML へは数と数の配列として書き出す。読み戻すと `integer` と普通の `array` になるので、`byte` / `byte[]` と宣言したメンバーへ直接読み込むと `type.mismatch` になる。
- 状態ファイル（`--state`）、`:serialize` / `:restore`、エンジン間の通信では、型を保ったまま往復する。`v0.4.0` 以前のエンジンには送らない。
- ファイルの読み書きは `muton.fs:read_bytes(path)` と `muton.fs:write(path, b)`（`append`・`write_atomic` も可）。圧縮は `muton.compress`（[stdlib.md](stdlib.md)）。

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
- **`define` の意味論（[ADR-014](design-decisions.md)）**:
  - `loop` ブロックの**先頭領域（他の通常文より前）にのみ記述可能**であり、`var` / `const` を許可する一方、`public` / `protected` / `private` 等の公開修飾子は構文エラーとなります（巻き上げの禁止）。
  - ループバウンダリーに対して **開始前に 1 回だけ実行される初期化処理** であり、ループ専用のプライベート空間に束縛されてループ終了時に破棄されます。
  - 通常の `var` を `loop` 内に記述した場合は、反復ごとに初期化されます。
- **`condition <expr>;` の意味論（[ADR-014](design-decisions.md)）**:
  - `loop` ブロックの**直下（トップレベル文）にのみ**任意の位置にいくつでも（複数回）記述可能です（`if` や子ブロックのネスト内への記述は構文エラー）。
  - 実行がその `condition` 文に到達したタイミングで `<expr>` を評価し、**`false` であれば直近の 1 階層の `loop` のみを即座に正常脱出（`break` 相当）** します（`true` の間ループを継続）。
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
- 親しみやすさのため `while` / `for` / `foreach` / `do-while` を糖衣構文として提供し、パーサ／脱糖フェーズで実体である `loop` ブロックへ展開します（[ADR-014](design-decisions.md)）：
  - **`for`**: `continue` 時も更新式（`step`）を必ず実行してから次反復ヘッダへ戻ります。
  - **`do-while`**: 純粋な `loop { body condition cond; }` へ脱糖され、`do-while` 内に `continue` がある場合は無限ループ可能性のコンパイル時警告を出力して受理します。
  - **`foreach`**: `in expr` はループ開始前に 1 回スナップショット評価され、`array`（および `stdin:lines` 等）を受理します（一般オブジェクト直接渡しは Fail-Fast、`obj:keys` / `obj:values` を明示）。
  - なお、式中の副作用演算子（`++` / `--`）は廃止されており、カウンタ増減は `i += 1;` / `i -= 1;` に統一しています（[ADR-013](design-decisions.md)）。
- **`switch` 文の `case` 拡張と `break` / `continue` のスコープ（[ADR-013](design-decisions.md)・[ADR-014](design-decisions.md)）**: `case` ラベルにはリテラルおよび変更不可な `const` 定数パス（`qualified_ident`）をカンマ区切りで複数指定できます（例: `case STATUS.OK, STATUS.CREATED: { ... }`）。可変 `var` の指定、対象式と `case` ラベルの型不一致（`integer` / `float` 混在を含む厳格一致）、および同一 `switch` 内の重複ラベルは Fail-Fast となります。`break;` は最内の `loop` または `switch` を抜け、`continue;` は最内の `loop` の次反復へ進みます（C スタイル）。

### 5.2 並行・隔離修飾子
- **`strict`（変数宣言の修飾子、[ADR-018](design-decisions.md)）**: `strict var stock = 10;` のように `var` 宣言に個別に付ける。strict 変数に触るブロックは、**読み取りでも書き込みでも**その変数を排他ロックする（共有読み取りは許さない）。保持期間はブロック開始（ロック取得）から確定（`[out]` のアタッチ完了）まで。
  - ブロック修飾子としての `strict`（`strict { }` / `strict loop { }` / `strict warding { }`）は廃止し、構文エラーとする。`strict const` も構文エラー（`const` は書き換えられないため）。
  - `warding` バウンダリー内の strict 変数は、バウンダリー単位の書き込みロックはそのままに、読むだけのブロックも当該変数をロックする。`unwarded` バウンダリー内では変数単位の排他ロックを読み取りにも適用する。
  - strict でない変数の読み取りはロックせず、ロック取得後のスナップショットを読む。strict は、別スクリプトとの並行時に「書かないバウンダリーの値を読んで別の場所に書く」write skew を、宣言 1 か所で防ぐためのもの。
  - 取り込み構文や公開（`public` / `protected`）を経ても strict 指定は引き継がれ、取り込み側で外すことはできない。リモートから触る場合は所有エンジンがロックする。
  - `func` から触る strict 変数は、その `func` を呼んだブロックの開始から確定までロックする。トップレベルは 1 文を 1 セルとして扱う。対象を静的に特定できない動的パスは、到達しうる strict 変数をすべてロックする（保守的）。`contract` は strict を照合しない。
  - `public shared`（複製参照のメッシュ）では strict のロックがエンジンをまたいで効かない。扱いは検討項目（ADR-018 5章）。
- **`warding` / `unwarded`**: バウンダリー宣言およびブロックのロック粒度を制御する修飾子（同時指定は構文エラー）。
  - `warding`（デフォルト）: 親メモリバウンダリー単位のロック。`unwarded` バウンダリーの変数を操作するブロックで明示的に `warding` を指定して境界ロックへ上書きすることも可能。
  - `unwarded`: 親バウンダリーロックを解除し、変数毎の個別ロックに切り替える。

### 5.3 公開レベル
- **`private`**（デフォルト）: ローカル限定。他の `mutonse`（gRPC 経由）からは不可視・アクセス不可。
- **`protected`**: 既存データへのリモートアクセス（Read / Write）を公開するが、**リモートからのオブジェクト拡張（新規 `var` 追加）は禁止**する。
- **`public`**: 既存データへのリモートアクセスに加え、**リモートからのオブジェクト拡張（`var mutonse.<id>.<ns>.<name> = ...;`）も許可**する（他ノードからは所有者プレフィックス `mutonse.<owner_id>.*` 付きでマウント）。
- **`public shared`**: 複数 `mutonse` ノード間で**統合共有名前空間**を宣言する（例：`public shared SharedRoom { var count = 0; }`）。接続ノード間で `mutonse.<id>.` プレフィックスを付けず直接 `SharedRoom.*` として双方向同期される。
- **不変性（`const` と `contract Freezable`）**:
  - `const X = 10;` / `const Defaults { ... }` は**解除不可の永続定数**（書き換え・削除・`:unfreeze` はすべて Fail-Fast）。同じ値での再宣言は通り、違う値での再宣言は `access.readonly` で止まる。状態ファイルからの復元後も同じ（`v0.4.0`、[ADR-026](design-decisions.md)）。`{}` やループの中の `const` はその場限りで、ループでは周回ごとに新しい定数になる。
  - 可変オブジェクトは標準ライブラリ `std/muton/freezable.mtn`（`public contract Freezable { func freeze; func unfreeze; func is_frozen; }`）および組み込み `:freeze` / `:unfreeze` / `:is_frozen` により動的に書き込み保護・解除でき、凍結状態も Object Graph（Undo / `try / recover`）で管理される。
### 5.4 メッセージングと `func`（ファンクタ）
- 任意のメモリ空間（オブジェクト）に対し `<target>:<func_name>` / `<target>:<func_name>(args...)` でメッセージ送信できる。
- **`func` 定義の 2 形態と名前解決（内→外の 2 段階解決）**:
  1. **バウンダリー内定義（固有メソッド）**: `SampleA { var num = 0; func Count { return num; } }` — `SampleA` 内の `private` 変数にもアクセス可能。本体の自由変数および短い名前の `func` 呼び出しは定義位置から 3 章「名前の配置と解決順」の順（自身のメンバー → ファイルバウンダリー → ローカルバウンダリー）で解決する。
  2. **独立定義（汎用・ライブラリ拡張の主軸）**: `func Count<T> { return T.count; }` — 元のオブジェクトを拡張せずに適用でき、`protected` なリモートオブジェクト（`mutonse.<id>.SampleB:Count`）にもそのまま使える。
- **戻り値 `return expr;`**: `func` やパイプライン `recover` ブロックから単一値を返す記法はすべて `return expr;` に統一されています（`stdout << SampleA:Count;` のようにストリーム連携可能）。関数およびパイプライン `recover` ブロックの外で `return` を記述すると構文エラー（Fail-Fast）になります。
- **固定長引数への統一（[ADR-012](design-decisions.md)）**: `func` の仮引数はすべて固定長であり、デフォルト引数・可変長引数・名前付き引数構文は持ちません（引数個数の不一致は即 Fail-Fast）。多数のオプションを扱う場合は、オプション用メモリバウンダリー（`contract` による必須検証 ＋ `v0.2.1` `Clonable` `:clone` ＋ `muton.collection` の `get_or`）または `snake_case` の別メッセージ名で表現します。
- **推奨コーディングスタイル（must ではなく推奨。詳細は [coding-style.md](coding-style.md)）**:
  - **オブジェクト空間・変数・メッセージ / `func` 名**: 小文字スネークケース（`snake_case`、例: `user`, `shared_room`, `to_json`, `is_frozen`）。
  - **`contract` 名**: パスカルケース（`PascalCase`、例: `Serializable`, `Dictionary`, `Freezable`）。
  - **定数（`const` / 数学定数）**: 大文字スネークケース（`SCREAMING_SNAKE_CASE`、例: `const MAX_RETRY = 3;`, `muton.math:PI`）。
- **メッセージ名前解決ルール（包含階層 L1 → L5 と明示修飾）**:
  - 短縮呼び出し `target:selector(args...)` はローカルの包含階層を内から外へ探索する（**`public shared` や結合メッシュへの暗黙ネットワーク探索は行わない**）：
    1. **L1（対象オブジェクト固有）**: `target` 自身のモジュール内 `func` / 固有 Rust ネイティブ / 固有 Wasm / 固有 gRPC プラグイン
    2. **L2 / L3（現在ブロック・現在スクリプト）**: 現在のスクリプトファイル／REPL 内で定義された独立 `func<T>`
    3. **L4（`import` ライブラリ）**: `import` された独立 `func<T>`（`.mtn` / ネイティブ / Wasm / gRPC は対等）。**複数の兄弟ライブラリに同名定義がある場合は後勝ちせず `AmbiguousMessage` で即停止（Fail-Fast）**
    4. **L5（全オブジェクト共通プリミティブ）**: `:ls`, `:count`, `:keys`, `:delete`, `:serialize`, `:restore`, `:freeze`, `:unfreeze`, `:is_frozen` 等
  - **明示修飾呼び出し `target:namespace.selector(args...)`**（例：`User:muton.serializable.to_text`, `Item:pkg.alpha.tag`）: 階層探索をバイパスして指定バウンダリーの関数を直接呼び出す（兄弟衝突の解消・L1 バイパス・`public shared` の明示コールに使用）。
    - **`:` 直後の `.` の解釈規則**: `:` の直後に続く `.` は常に明示修飾名前空間（ADR-002）として解釈される。メッセージ送信の戻り値に対して `.` アクセスを行いたい場合は、`obj:msg().field` のように `()` を明示する（または `(obj:msg).field` と記述する）。
- **構造的契約（`contract` — [ADR-016](design-decisions.md)）**:
  - 実装継承や値条件による DbC を持ち込まない軽量な構造的型付けとして、`var` / `const` フィールド（可変性を含め厳格一致）と必須 `func`（仮引数名は無視し、引数個数および契約側が指定した引数型・戻り値型制約 `: T` の一致を検証）を宣言できる。
  - **オブジェクト宣言への直接付与**: `logger : Streamable { ... }` や `public user : UserSchema, Serializable { ... }` のようにバウンダリー定義自体に契約を付与できる。構築完了時に L1・L5 のみで即時検証し、実行中も必須フィールドの `:delete` や契約違反の型代入を `contract.violation` で即座に拒否する（`try` / `recover` 内では自動ロールバック）。
  - **ジェネリクス関数制約**: `func read<T : Countable> { ... }` では L1・L5 に加え、呼び出し側スコープの独立 `func<T>`（L2〜L4）による後付け拡張も充足対象として認める。
  - なお、未使用の型キーワード `accessor` は廃止され、通常の識別子として利用可能（`type_keyword` はプリミティブ 5 型に純化）。
  - 型キーワード（`integer` / `float` / `string` / `bool` / `array`）は、`.` の後ろのメンバー名としては使える（`o.string`、`o.array = [1];`、`muton.array`）。JSON のキーを `load_json` で読んだ値も `o.string` で読める。`var string = 1;` のような宣言（バウンダリーの中を含む）には使えない（[ADR-021](design-decisions.md) 2.6）。
- **軽量ラムダ式と明示スナップショットキャプチャ（[ADR-020](design-decisions.md)）**:
  - 構文: `func [cap1, opt.port](params) [: ret] { ... }`（キャプチャなしは `func (x) { ... }` または `func [](x) { ... }`）。`func` を省略したアロー構文（`[]() => {}` / `(x) => expr`）は、返り値の暗黙性・曖昧さを避けて ADR-007 の明示 `return` と構文の一貫性を保つため不採用（[ADR-021](design-decisions.md)）。
  - 配置制約: **関数呼び出し・メッセージ呼び出しの引数位置にのみ**記述可能（変数代入・配列・戻り値・`ObjectGraph`・`public`・`:serialize`・gRPC/Wasm には保持しない）。名前付き `func` 識別子も同様に引数渡し・中継渡しできる。
  - 分離規則: `[cap]` で明示した値・バウンダリーのみ生成時にスナップショット複製して取り込む。未キャプチャの外側変数は、読み取り・代入・メッセージの対象のいずれでも `name.undefined` で Fail-Fast する（書き込みが黙って消えることはない）。ローカル再代入は外側へ伝搬せず、`return` はラムダ自身からのみ抜ける。ラムダから呼んだ名前付き `func` は通常どおり外側変数を読み書きできる。
  - 複製: バウンダリーを別の変数へ入れるときは `var copy = opt:clone;` と明示する（直接代入 `var copy = opt;` は `contract.violation`）。
  - 仮引数で受けた callable は `func [f](x) { return f(x); }` のようにキャプチャできる（呼び出しの間だけ有効で、持ち出し不可）。メッセージセレクタ渡し（`xs:map(:len)`）は採用しない（ADR-020 4 章）。

### 5.5 トランザクショナル動的エラー回復（`try` / `retry` / `recover` / `bail`）
- `muton` は `throw exception` による大域ジャンプや例外型階層（`Throwable`）を持たない。通常スクリプト実行（非 REPL）において**唯一発生する自動ロールバック機構**であり、エラー発生時は必ず**ブロック実行前のクリーンな状態へロールバック**した上で、回復修飾子が付与されている場合のみ `recover` ブロックを実行する（詳細は [ADR-010](design-decisions.md)）：
  1. `try { ... } recover (err) { ... }` — 失敗時に途中変更をすべてロールバックし、構造化 `err` バウンダリーを受け取って回復処理を実行。
  2. `retry(N) { ... } [recover (err) { ... }]` — 一時障害（`err.retryable == true`）時は各失敗ごとに実行前状態へロールバックして最大 `N` 回まで再試行。`bail` や型・算術・契約エラー等の非一時障害（`err.retryable == false`）が発生した場合は残り試行回数を即座に打ち切り（1 回で停止）、ロールバックして `recover`（省略時は Fail-Fast 停止）へ直行する。
  3. `expr >> ... >> recover (err) { return fallback; }` — パイプライン途中での失敗をロールバックし、`return` 文でフォールバック値を返す。
- **ロールバックの範囲（[ADR-019](design-decisions.md#adr-019-ロールバックはエンジン内の未確定変更だけを戻し外部-io-は取り消さない)）**: ロールバックが戻すのは、エンジン内の未確定の変更（変数・バウンダリーの値、凍結状態など）だけである。ファイル出力（`muton.fs:write` 等）、ネットワーク（`curl`、MCP 等）、`stdout` / `stderr` などの外部 I/O は取り消さない。`bail` や回復修飾子なしの Fail-Fast 停止でも同じで、失敗した時点までに行った外部 I/O はそのまま残る。
  - ファイル出力は、どこで止まったかが失敗の手がかりになるため残す。エンジンが保証できない取り消しは仕様に含めない。
  - `retry(N)` は外部 I/O を試行の回数だけ繰り返しうる。再試行してよいか（冪等性・重複防止）は書き手が判断する。相手が失敗を返した通信（`http.status`・`remote.error`）と、応答が来なかった通信（`net.timeout`・`net.response_lost`）も再送する。応答が来なかった場合は、相手が処理済みなら二重に実行される（防ぎ方は [ADR-023](design-decisions.md) 2.1）。また、試行はブロックの先頭からやり直すので、途中まで成功した通信も再送される。避けるには、`retry` を分けるか、ファイルなど `retry` の外に残る印で判定する。`retry` の中で書き換えた変数は失敗のたびに元へ戻るので、印に使えない（[ADR-024](design-decisions.md) 4 章）。
  - **推奨: 通信に対する `retry` は、通信ごとに分けて書く。** 1 つの `retry` に複数の通信をまとめると、どの通信が失敗したかを `recover` の中で条件分けして書くことになる。分ければ、`recover` はその通信の失敗だけを扱えばよい。まとめて書くことも認め、エラーにも警告にもしない（書いたとおりに、ブロック全体を繰り返す）。
  - 失敗時に残ると困る外部 I/O は、検証を `try` の中で済ませてから外で行う。取り消し可能なファイル操作が必要な場合は、拡張機能（例: 確定時に反映する recoverable file stream）で提供する。
- **緊急脱出構文 `bail`（終端文）**:
  - ユーザーコードから意図的にロールバック離脱を行うための終端文。引数はユーザーコード（`integer`）と理由メッセージ（`string`）のみに厳格限定される：
    - `bail;`（`user_code = -1`, `message = ""`）
    - `bail "reason";`（`user_code = -1`, `message = "reason"`）
    - `bail 1;`（`user_code = 1`, `message = ""`）
    - `bail 1, "reason";`（`user_code = 1`, `message = "reason"`）
  - **関数境界を越える伝播**: `bail` は `return` と異なり、`func` の境界を越えて最も内側の `try` / `retry` / `>> recover` までロールバックしながら伝播する。捕捉する `recover` が存在しない場合（トップレベル到達時）は Fail-Fast 停止となる。`recover` の中の `bail` は、その `recover` の外側へ抜ける。
  - **止まる範囲（[ADR-025](design-decisions.md)、`v0.3.1`）**: 捕捉されない失敗（`bail` 以外のエラーも同じ）は、その `{}` と、それを待つ `{}` だけに及ぶ。無関係な `{}` は必ず最後まで動き、変更も確定する。一緒に止めたい処理は同じ `{}` に入れる。終了コードは `1` で、複数の失敗は書いた順にすべて表示する。
  - なお、`assert` / `fail` 等の検証構文は言語コアには持たず、標準ライブラリ `muton.test`（`v1.0.0` 予定）へ分離する。
- **構造化 `err` モデル（読み取り専用バウンダリー）**:
  - `recover (err)` に渡される `err` は解除不可の読み取り専用バウンダリーであり、ユーザーによる書き換え・`err.code` の偽装は禁止される。
  - **コア層**:
    - `err.code`（`string`）: システム専用の機械判別コード（変更不可。`bail` 実行時は常に `"user.bailed"`）。
    - `err.user_code`（`integer`）: `bail` で渡されたユーザーコード（未指定時およびシステム起因エラー時は一律 `-1`）。
    - `err.message`（`string`）: 人間向けの説明文。
    - `err.retryable`（`bool`）: 一時障害フラグ（`bail` や型・算術・契約エラーでは `false`、CAS 競合や通信一時断等では `true`）。
    - `err.attempts`（`integer`）: 実行された試行回数。
  - **診断・コードアシスト層**（`v0.2.0`〜`v1.0.0` で段階整備）:
    - `err.span`（バウンダリー）: 発生位置情報（未付与時は空バウンダリー）。
    - `err.boundary`（`string`）: 失敗対象のメモリバウンダリー完全修飾パス（未該当時は `""`）。
    - `err.hint`（`string`）: 修正方針ヒント（未該当時は `""`）。
    - `err.facts`（バウンダリー）: エラー種別ごとの構造化事実データ（未付与時は空バウンダリー）。

### 5.6 スクリプトの終わり（`muton.script:exit`、`v0.4.1`、[ADR-029](design-decisions.md)）

スクリプトの末尾には、暗黙の `muton.script:exit(0)` があります。終了コードを変えたいときに、`exit(n)` を明示して書きます。

```mutons
import muton.script;
var changed = 0;
{ changed = 2; }
if (changed > 0) { muton.script:exit(3); }   // 差分あり
stdout << "差分なし\n";                       // 上で終わったときは動かない。終了コードは 0
```

- 途中に書くと、そこがスクリプトの末尾になります。前に書いた `{}` は最後まで動き、後に書いた文と `{}` は動きません。
- 捕まらない失敗があると、終了コードは 1 です。`exit(0)` や `exit(3)` を書いていても 1 になるので、失敗は隠れません。`recover` で受けた失敗は含みません。
- `exit` までの変更は確定します。取り消して止めたいときは `bail` を使います。

---

## 6. ブロック IR への変換仕様（[ADR-014](design-decisions.md)）

コンパイラはスクリプトを処理機単位のブロック IR へ変換し、`mutonse` へ引き渡す。ループの `condition <expr>;` もすべて `body` 内の条件脱出へ統一展開し、通常ブロックと `loop` ブロックの構造を `init` / `body` / `finish` の 3 ブロックへ一本化している。

```text
{
    init {
        // var / define 宣言（新規作成）および [in]（外部参照）
    }
    body {
        // ループ時は先頭セーフポイント（yield + キャンセル検査）を単一配置
        // 実行本体（condition は条件脱出として展開）
    }
    finish {
        // [out]（外部出力・アタッチ）
    }
}
```

---

## 7. UML オブジェクト図生成

スクリプト構文および Block IR から、以下の UML 図を **Mermaid** / **PlantUML** 形式で出力する機能を言語ツールチェインとして提供する：

1. **オブジェクト図**（MVP）: `warding` / `unwarded`（メモリバウンダリー）、`var`（型サジェスチョン・`public` 可視性）、および `import`・外部参照の依存矢印（`..>`）を可視化。
2. **シーケンス図**（MVP）: 各ブロック（処理機）とメモリバウンダリー間の `[in]` 収集・ロック（`warding` / `unwarded` / strict 変数）・`[out]` アタッチの流れを時系列で可視化。
3. **並列依存 DAG / アクティビティ図**（MVP）: ブロック間の Promise 依存関係（`[out]` → `[in]` 等）と、並列実行可能なブロックの分岐・合流を可視化。
4. **コンポーネント図 / 配置図**（将来: フェーズ 4 以降）: 複数 `mutonse` 間の gRPC 接続と `public` 名前空間によるオブジェクトメッシュ構成を可視化。

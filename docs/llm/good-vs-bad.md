# まとん 良い例 / 悪い例 対比集

LLM が他の言語の癖でまとん（muton script）を書き間違えやすい箇所を、悪い例と良い例の組で並べています。

- `// ❌ BAD` で始まるコードブロックは **書いてはいけない例** です。手本として真似しないでください。
- `// ⚠️ AVOID` で始まるコードブロックは、動くが推奨しない書き方です。
- `// ✅ GOOD` で始まるコードブロックが正しい書き方です。
- 各 BAD の「結果:」は実際に `muton_cli` v0.4.1 で実行したときの結果です。GOOD はすべて v0.4.1 でそのまま動きます（`scripts/check-llm-docs.sh` で検証）。

言語の要点は [llms.txt](../../llms.txt)、慣用的なサンプルは [examples/llm/](../../examples/llm/README.md) を見てください。

---

## 1. 存在しない構文

### 1.1 インクリメント `++` / `--`（ADR-013 で廃止）

```muton
// ❌ BAD: ++ は廃止。結果: LexError '++' operator is removed
var i = 0;
i++;
```

```muton
// ✅ GOOD: 複合代入を使う
var i = 0;
i += 1;
stdout << i << endl;
```

### 1.2 単項 `~` とビット演算子（ADR-013）

```muton
// ❌ BAD: 単項 ~ は廃止。結果: LexError unary '~' operator is removed
var m = ~5;
```

```muton
// ✅ GOOD: muton.math の関数を使う
import muton.math;
var m = muton.math:bit_not(5);
var both = muton.math:bit_and(0b1100, 0b1010);
stdout << m << " " << both << endl;
```

### 1.3 class / object / module

```muton
// ❌ BAD: class / object / module キーワードは無い。結果: ParseError
object counter {
    var n = 0;
}
```

```muton
// ✅ GOOD: 名前 { } がそのままメモリバウンダリー（既定は warding）
counter {
    var n = 0;
    func bump { n += 1; }
}
counter:bump;
stdout << counter.n << endl;
```

### 1.4 null と Nullable（ADR-011）

```muton
// ❌ BAD: null は無い。結果: undefined variable 'null'
var nick = null;
```

```muton
// ❌ BAD: T? も無い。結果: LexError unexpected character '?'
var nick : string? = "a";
```

```muton
// ✅ GOOD: 必ず実値で初期化する。「未設定」は空文字や -1 など型の中の値で表す
var nick = "";
var retry_count = -1;
stdout << (nick == "") << " " << retry_count << endl;
```

```muton
// ✅ GOOD: 外部 JSON の null は muton.json.NULL に隔離されるので、使う前に実値へ確定させる
import muton.json;
profile { }
"{\"nick\":null}" >> profile:load_json;
var nick : string = profile.nick >> muton.json:or_else("guest");
stdout << nick << endl;
```

### 1.5 throw / 例外 / assert（ADR-010）

```muton
// ❌ BAD: throw は無い。結果: ParseError
throw "invalid port";
```

```muton
// ❌ BAD: assert は言語に無い。結果: undefined function
var port = 0;
assert(port > 0);
```

```muton
// ✅ GOOD: 続行できない状態は bail で抜け、try / recover で受ける
var port = 0;
try {
    if (port <= 0) { bail 1, "port must be positive"; }
} recover (err) {
    stdout << err.code << " " << err.user_code << " " << err.message << endl;
}
```

### 1.6 ラムダ・三項演算子・elif・文字列補間

```muton
// ❌ BAD: ラムダは呼び出しの引数にだけ書ける。変数には入れられない（ADR-020）。結果: ParseError
var f = func(a) { return a; };
```

```muton
// ❌ BAD: 三項演算子は無い。結果: LexError unexpected character '?'
var ok = true;
var x = ok ? 1 : 2;
```

```muton
// ❌ BAD: elif は無い。結果: ParseError
var x = 1;
if (x == 1) { stdout << "a"; } elif (x == 2) { stdout << "b"; }
```

```muton
// ❌ BAD: 文字列補間は無い。エラーにならず "n=${n}" がそのまま出るので特に注意
var n = 1;
stdout << "n=${n}" << endl;
```

```muton
// ✅ GOOD: 名前付き func、if / else if / else、<< の連結を使う
func identity(a) { return a; }
var ok = true;
var x = 0;
if (ok) { x = 1; } else { x = 2; }
if (x == 1) { stdout << "a"; } else if (x == 2) { stdout << "b"; }
var n = identity(1);
stdout << " n=" << n << endl;
```

### 1.7 括弧・波括弧の省略

```muton
// ❌ BAD: 条件の括弧も、本体の波括弧も省略できない。結果: ParseError
var x = 1;
if x == 1 { stdout << "a"; }
```

```muton
// ❌ BAD: 結果: ParseError expected '{'
var x = 1;
if (x == 1) stdout << "a";
```

```muton
// ✅ GOOD
var x = 1;
if (x == 1) { stdout << "a" << endl; }
```

### 1.8 JSON リテラル

```muton
// ❌ BAD: { } は JSON ではなくバウンダリー。式の位置には書けない。結果: ParseError
var config = { "host": "localhost", "port": 8080 };
```

```muton
// ✅ GOOD: バウンダリーとして宣言する。JSON 文字列から作るなら load_json
import muton.json;
config {
    var host = "localhost";
    var port = 8080;
}
from_json { }
"{\"host\":\"example.com\"}" >> from_json:load_json;
stdout << config:to_json << " " << from_json.host << endl;
```

---

## 2. 宣言

### 2.1 初期値なしの宣言

```muton
// ❌ BAD: 初期値は必須。結果: ParseError expected '='
var count;
```

```muton
// ✅ GOOD
var count = 0;
var name : string = "";
stdout << count << name << endl;
```

### 2.2 ストリーム演算子での初期化

```muton
// ❌ BAD: 宣言の初期化は = だけ。結果: ParseError expected '=', found '<<'
var line << stdin;
```

```muton
// ✅ GOOD
var line = stdin:read_line;
stdout << (line == "") << endl;
```

### 2.3 デフォルト引数・可変長引数（ADR-012）

```muton
// ❌ BAD: デフォルト引数は無い。結果: ParseError
func connect(host, port = 8080) { return host; }
```

```muton
// ✅ GOOD: 関数名を分ける（選択肢が多いときはオプション用バウンダリーを渡す）
func connect(host : string) : string { return connect_port(host, 8080); }
func connect_port(host : string, port : integer) : string { return host + ":" + port:string; }
stdout << connect("localhost") << " " << connect_port("localhost", 9000) << endl;
```

### 2.4 引数の個数違い

```muton
// ❌ BAD: 引数は固定長。足りない・多いは停止。結果: func 'add' expected 2 argument(s), got 1
func add(a, b) { return a + b; }
var r = add(1);
```

### 2.5 値を返さない関数の結果を使う（ADR-011）

```muton
// ❌ BAD: return の無い func の結果は代入できない。結果: cannot assign void result
func log_it { var a = 1; }
var r = log_it();
```

```muton
// ✅ GOOD: 結果が要るなら return する。要らないなら文として呼ぶ
func log_it { stderr << "logged" << endl; }
func answer : integer { return 42; }
log_it();
var r = answer();
stdout << r << endl;
```

---

## 3. 型と変換

### 3.1 暗黙の型変換

```muton
// ❌ BAD: string と integer は足せない。結果: cannot add String and Int
var label = "port:" + 8080;
```

```muton
// ❌ BAD: 宣言の型と値が違う。結果: TypeError expects type 'integer'
var port : integer = "8080";
```

```muton
// ✅ GOOD: :string / :integer で明示的に変換する
var label = "port:" + 8080:string;
var port : integer = "8080":integer;
stdout << label << " " << port << endl;
```

### 3.2 C 風キャスト（ADR-008）

```muton
// ❌ BAD: (integer)x は廃止。結果: ParseError
var n = (integer)"5";
```

```muton
// ✅ GOOD
var n = "5":integer;
var m = "6" >> :integer;
stdout << n + m << endl;
```

### 3.3 変換は厳密（勝手にトリム・丸めしない）

```muton
// ❌ BAD: 前後の空白は勝手に落とさない。結果: cannot convert string ' 80 ' to integer
var p = " 80 ":integer;
```

```muton
// ❌ BAD: 小数部の切り捨ては情報欠落なので停止。結果: cannot convert float 3.9 to integer without precision loss
var n = 3.9:integer;
```

```muton
// ✅ GOOD: トリムや丸めは自分で明示する
import muton.str;
import muton.math;
var p = " 80 " >> muton.str:trim >> :integer;
var n = 3.9 >> muton.math:floor >> :integer;
stdout << p << " " << n << endl;
```

### 3.4 truthy な条件

```muton
// ❌ BAD: 条件は bool だけ。結果: TypeError if condition expects bool, got Int(1)
var count = 1;
if (count) { stdout << "has items"; }
```

```muton
// ❌ BAD: && / || も bool だけ。結果: TypeError operator '&&' expects bool
var ok = 1 && true;
```

```muton
// ✅ GOOD: 比較を書いて bool にする
var count = 1;
var name = "a";
if (count > 0 && name != "") { stdout << "has items" << endl; }
```

### 3.5 配列の結合

```muton
// ❌ BAD: 配列同士の + は無い。結果: cannot add Array and Array
var xs = [1] + [2];
```

```muton
// ✅ GOOD: :push で追加する
var xs = [1];
foreach (var v in [2, 3]) { xs:push(v); }
stdout << xs:len << endl;
```

---

## 4. 制御構文

### 4.1 condition / define の位置（ADR-014）

```muton
// ❌ BAD: condition は loop の直下だけ。if の中には書けない。結果: ParseError
loop {
    define var i = 0;
    if (i > 2) { condition false; }
    i += 1;
}
```

```muton
// ❌ BAD: define は loop の先頭だけ。結果: ParseError 'define' must appear at the beginning
loop {
    var a = 1;
    define var i = 0;
    condition i < 3;
    i += 1;
}
```

```muton
// ✅ GOOD: define を先頭に、condition は loop 直下の好きな位置に（複数可）
loop {
    define var i = 0;
    condition i < 10;
    i += 1;
    condition i <= 2;
    stdout << i;
}
stdout << endl;
```

### 4.2 foreach でバウンダリーを直接回す

```muton
// ❌ BAD: foreach は配列と stdin:lines だけ。結果: 停止する
scores { var alice = 80; }
foreach (var k in scores) { stdout << k; }
```

```muton
// ✅ GOOD: :keys / :values を明示する
import muton.collection;
scores { var alice = 80; var bob = 95; }
foreach (var k in scores:keys) { stdout << k << "=" << scores[k] << " "; }
stdout << endl;
```

### 4.3 switch の case に var

```muton
// ❌ BAD: case ラベルはリテラルか const だけ。結果: switch case label 'one' must be a const value
var one = 1;
var x = 1;
switch (x) { case one: { stdout << "1"; } }
```

```muton
// ✅ GOOD: const バウンダリーで定数表を作る。複数ラベルはカンマ区切り。fall-through は無い
const KIND { const ONE = 1; const TWO = 2; }
var x = 2;
switch (x) {
    case KIND.ONE: { stdout << "one" << endl; }
    case KIND.TWO, 3: { stdout << "two or three" << endl; }
    default: { stdout << "other" << endl; }
}
```

### 4.4 return の位置

```muton
// ❌ BAD: return は func と >> recover の中だけ。結果: ParseError
return 1;
```

### 4.5 bail の引数

```muton
// ❌ BAD: bail の引数は integer と string だけ。結果: bail argument must be integer or string
bail 1.5;
```

---

## 5. ブロックと並行実行

### 5.1 ロックやスレッドを自分で書こうとする

```muton
// ❌ BAD: Thread / Mutex / spawn / lock といった API は無い（他言語の書き方を持ち込まない）
var t = Thread:spawn(work);
mutex:lock;
```

```muton
// ✅ GOOD: 処理を { } で分けるだけ。依存の無いブロックは自動で並列に、依存のあるブロックは順に実行される
var a = 0;
var b = 0;
{ a += 1; }
{ b += 1; }
stdout << a + b << endl;
```

### 5.2 最初から unwarded / strict var を付けて回る

```muton
// ⚠️ AVOID: 動くが、根拠なく unwarded や strict var を付けない（まずは既定の warding で書く）
// strict は読み取りまで排他するので、付けた変数に触るブロックはすべて待ち合う
unwarded config { strict var host = "a"; strict var port = 1; }
{ config.port += 1; }
{ stdout << config.port << endl; }
// ❌ BAD: ブロック修飾子の strict は廃止（ADR-018）。構文エラーになる
// strict { config.port += 1; }
```

```muton
// ✅ GOOD: 既定（warding）で書き、別変数を並行に書く必要が計測で分かった所だけ unwarded にする
config { var host = "a"; var port = 1; }
{ config.port += 1; }
unwarded stats { var hits = 0; var misses = 0; }
{ stats.hits += 1; }
{ stats.misses += 1; }
stdout << config.port << " " << stats.hits + stats.misses << endl;
```

```muton
// ✅ GOOD: 読んだ値をもとに別のバウンダリーへ書く対象の変数だけを strict にする
// 別スクリプトが同時に同じ判定をしても、stock を読むブロックは待ち合うので reserved が stock を超えない
inventory { strict var stock = 1; }
orders { var reserved = 0; }
{ if (inventory.stock > orders.reserved) { orders.reserved += 1; } }
```

---

## 6. エラー処理

### 6.1 err を書き換える

```muton
// ❌ BAD: err は読み取り専用。err.code の書き換えは拒否される
try { bail 1; } recover (err) { err.code = "my.error"; }
```

```muton
// ✅ GOOD: 自分の分類は bail の user_code で渡す
const ERROR_CODE { const INVALID = 1; const NOT_FOUND = 2; }
try { bail ERROR_CODE.NOT_FOUND, "missing"; } recover (err) {
    if (err.code == "user.bailed" && err.user_code == ERROR_CODE.NOT_FOUND) {
        stdout << "not found: " << err.message << endl;
    }
}
```

### 6.2 retry で恒久的な失敗を繰り返そうとする

```muton
// ⚠️ AVOID: bail や型エラーは retryable == false なので、retry(5) でも 1 回で打ち切られる
var attempts = 0;
retry(5) { attempts += 1; var n = "abc":integer; } recover (err) { stdout << err.attempts << endl; }
```

```muton
// ✅ GOOD: 変換の失敗のような恒久的な失敗は >> recover で代替値にする（retry は通信の一時断などに使う）
var n = "abc" >> :integer >> recover (err) { return 0; };
stdout << n << endl;
```

### 6.3 失敗し得る処理を裸で書く

```muton
// ⚠️ AVOID: 無いファイルを読むとスクリプト全体が停止する
import muton.fs;
var text = muton.fs:read("target/no-such-file.txt");
```

```muton
// ✅ GOOD: 失敗し得る I/O には代替値か recover を用意する
import muton.fs;
var text = "target/no-such-file.txt" >> muton.fs:read >> recover (err) { return ""; };
stdout << (text == "") << endl;
```

### 6.4 try の中に取り消せない処理や確実に残したい出力を置く

```muton
// ⚠️ AVOID: ロールバックは外部 I/O を取り消さない（ADR-019）。try が失敗しても
//           "saving" の出力とファイルは残り、成功したように見える
import muton.fs;
try {
    stdout << "saving" << endl;
    muton.fs:write("target/muton-llm-out.txt", "x");
    bail "failed later";
} recover (err) { }
```

```muton
// ✅ GOOD: 計算と検証を try の中で、出力と取り消せない I/O は確定してから外で行う
import muton.fs;
var data = "";
var ok = false;
try {
    data = "x";
    ok = true;
} recover (err) {
    stderr << "failed: " << err.message << endl;
}
if (ok) {
    muton.fs:write("target/muton-llm-out.txt", data);
    stdout << "saved" << endl;
}
```

### 6.5 複数の通信を 1 つの retry にまとめる

```muton
// ⚠️ AVOID: notify が失敗すると、成功済みの pay も再送される。recover も通信ごとに条件分けが要る
func pay() { return "R-1"; }              // 実際には muton.http:post などの通信
func notify(receipt) { return receipt; }  // 同上
retry(3) {
    var receipt = pay();
    notify(receipt);
} recover (err) { stdout << "pay か notify が失敗: " << err.code << endl; }
```

```muton
// ✅ GOOD: 通信ごとに retry を分け、recover はその通信の失敗だけを扱う
func pay() { return "R-1"; }              // 実際には muton.http:post などの通信
func notify(receipt) { return receipt; }  // 同上
var receipt = "";
retry(3) { receipt = pay(); } recover (err) { bail 1, "pay: " + err.code; }
retry(3) { notify(receipt); } recover (err) { stdout << "notify: " << err.code << endl; }
```

---

## 7. バイト列（v0.4.1、ADR-028）

### 7.1 `byte` への代入と変換

```muton
// ❌ BAD: 整数のリテラルは integer。byte には自動で変わらない。結果: TypeError expects type 'byte'
var c:byte = 0xFF;
```

```muton
// ❌ BAD: byte 同士の演算は byte のまま。255 を超えると止まる。結果: math.overflow
var c = 200:byte + 100:byte;
```

```muton
// ✅ GOOD: 変換を書く。255 を超えうる計算は integer で行い、最後に :byte で戻す
var c:byte = 0xFF:byte;
var a = 200:byte;
var b = 100:byte;
var avg = ((a:integer + b:integer) / 2):byte;
stdout << c << " " << avg << endl;
```

### 7.2 文字列とバイト列

```muton
// ❌ BAD: string と byte[] は別物。:string も :byte[] も UTF-8 の変換はしない。結果: 停止する
var data = "abc":byte[];
```

```muton
// ✅ GOOD: UTF-8 との変換は muton.bytes で書く
import muton.bytes;
var data = muton.bytes:from_utf8("abc");
data:push(0x21:byte);
stdout << data >> muton.bytes:to_utf8 << endl;
```

---

## 8. 書き味

### 8.1 入れ子の関数呼び出し

```muton
// ⚠️ AVOID: 動くが読みにくい
import muton.str;
var s = muton.str:upper(muton.str:replace(muton.str:trim("  a-b  "), "-", "_"));
stdout << s << endl;
```

```muton
// ✅ GOOD: 2 段以上の変換は >> で左から右へ
import muton.str;
var s = "  a-b  " >> muton.str:trim >> muton.str:replace("-", "_") >> muton.str:upper;
stdout << s << endl;
```

### 8.2 << と比較の優先順位

```muton
// ⚠️ AVOID: << は比較より優先順位が低い。これは stdout << (a == b) と解釈される（意図どおりなら可）
var a = 1;
var b = 1;
stdout << "same? " << a == b << endl;
```

```muton
// ✅ GOOD: 意図を括弧で明示する
var a = 1;
var b = 1;
stdout << "same? " << (a == b) << endl;
```

### 8.3 参照のつもりで代入する

```muton
// ⚠️ AVOID: 参照は無い。b を変えても a は変わらない（他言語の感覚で書くと取り違える）
var a = [1];
var b = a;
b:push(2);
stdout << a:len << endl;
```

```muton
// ✅ GOOD: 共有したい状態は名前付きバウンダリーに置き、パスでアクセスする
store {
    var count = 1;
    func add { count += 1; }
}
store:add;
stdout << store.count << endl;
```

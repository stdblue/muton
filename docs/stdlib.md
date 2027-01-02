# 標準ライブラリ & 契約リファレンス (`docs/stdlib.md`)

`muton` の標準機能は、言語コアを肥大化させないために **第 0 層（`.mtn` 契約ライブラリ）** と **第 3 層（Rust ネイティブライブラリ）** に整理されています。

---

## 1. 第 0 層：`.mtn` 契約ライブラリ（`std/muton/`）

### `muton.collection`（[collection.mtn](../std/muton/collection.mtn)）
`muton` では **すべてのオブジェクト／名前空間がそのまま辞書（Dictionary）** です。

- **基本プリミティブ（全オブジェクト共通）**: `Obj["key"]`, `Obj["key"] = val`, `:count`, `:keys`, `:delete(key)`, `:len`, `:push(item)`
- **契約**:
  - `Collection { func count; }`
  - `Dictionary { func keys; func delete(key); }`
- **提供 `func<T>`**:
  - `size` / `is_empty`（`<T : Collection>`）
  - `has(key)` / `get(key)` / `get_or(key, fallback)` / `set(key, value)` / `remove(key)` / `values` / `clear`（`<T : Dictionary>`）

### `muton.serializable`（[serializable.mtn](../std/muton/serializable.mtn)）
オブジェクト単位のテキスト（`MUTON_TEXT_V1`）／Protobuf バイナリ（`MTNB\x01`）永続化を提供します。

- **契約**: `Serializable { func serialize; func restore(data); }`
- **提供 `func<T : Serializable>`**: `to_text`, `to_binary`, `save_text(path)`, `save_binary(path)`, `load(path_or_data)`
- モジュール内に `func serialize { ... }` を定義すると、カスタム形式へ自然にオーバーライドできます。

### `muton.freezable`（[freezable.mtn](../std/muton/freezable.mtn)）
解除不可の `const` とは別に、動的な書き込み保護スイッチを提供します（凍結状態も Object Graph で Undo 可能）。

- **契約**: `Freezable { func freeze; func unfreeze; func is_frozen; }`
- **組み込みメッセージ**: `:freeze`, `:unfreeze`, `:is_frozen`
- **提供 `func<T : Freezable>`**: `toggle_freeze`

### `muton.clonable`（[clonable.mtn](../std/muton/clonable.mtn)）
オブジェクト／値のスナップショット複製契約を提供します（[ADR-012](design-decisions.md)・[ADR-020](design-decisions.md)）。

- **契約**: `Clonable { func clone; }`
- **組み込みメッセージ**: `:clone`（`const` / `frozen` なバウンダリーの複製は可変な新規バウンダリーを返す。`void`・`stdin`・`stdout`・`stderr`・`muton.stdio`・`muton.env`・`muton.fs` は `contract.violation` で拒否）
- **提供 `func<T : Clonable>`**: `clone_of`
- バウンダリーの直接代入（`var copy = obj;`）は拒否され、明示的な `:clone`（`var copy = obj:clone;`）が必要です。

### `muton.json`（[json.mtn](../std/muton/json.mtn)）
`muton` の `{ ... }` を JSON リテラルと混同させないため、JSON 変換は独立ライブラリとして提供されます。また、外部 JSON の `null` 値はコア `null` を使わず `muton.json.NULL` に隔離されます（[ADR-011](design-decisions.md)）。

- **定数**: `muton.json.NULL`（JSON の `null` 値を表す不変センチネル）
- **提供 `func<T : Serializable>` / 補助関数**:
  - `to_json`: ネストしたオブジェクト空間を JSON 文字列へ変換
  - `load_json(json_str)`: 外部 JSON 文字列をオブジェクト空間へ展開（`>>` パイプライン対応）
  - `muton.json:or_else(val, fallback)` / `muton.json:is_null(val)`: JSON `null` を非 NULL のプリミティブ値へ明示変換・判定
- **配列内オブジェクトと空オブジェクト `{}`（`KNOWN_ISSUES #29` 解消）**: コア `Value` / ABI を変更せず、`muton.json.NULL` と同様の隔離センチネル（`\u{0000}muton.json.OBJ:...`）で保持します。`load_json` → `to_json` の往復で配列内オブジェクト（トップレベル配列・入れ子配列含む）および空オブジェクト `{}` の JSON 構造がそのまま保たれます（通常の文字列要素 `"{\"a\":1}"` は文字列のまま保持）。要素の中身は `o.rows[0] >> r:load_json;` でオブジェクト空間へ展開して読み取ります（`o.rows[0].age` のようなドットアクセスは対象外）。センチネルは保存用の印で、出力・比較・`:len`・連結・文字列関数・プラグインの引数では JSON の文字列だけが見えます（`v0.3.2`）。`o.rows[0]:string` は印のないただの文字列になり、`to_json` でも文字列として書き出されます。

- **特別なキー（`v0.3.2`）**: `.`・`=`・改行を含むキーや空文字のキーも、そのまま保ちます。`o["a.b"]` は、まず `a.b` というキーを探し、なければ `o.a.b` を指します。`:keys` が返す名前は、そのまま `o[k]` に使えます。
- **整数から `float` への昇格（JSON の復元だけの特例、`v0.3.2`）**: JSON は整数と小数を区別しないため、JSON の整数は `float` と宣言したメンバーに入ります（`{"f":1}` で `f` は `1.0`）。大きな整数の丸めは `:float` と同じです。
  - 逆は認めません。JSON の `1.0` は `integer` のメンバーに入らず、`type.mismatch` です。文字列や真偽値からの変換もしません。
  - `muton.json:to_text` が作った文字列（1 行目が `MUTON_TEXT_V1 json`）を `:restore` する場合も、JSON の復元として扱います。`:serialize` で作ったデータの `:restore`、代入、引数には適用しません（`var f:float = 1;` はエラーのまま）。
- **型と入れ子（`v0.3.2`）**: `load_json` と `:restore` は、宣言した型と違う値を `type.mismatch`（契約のフィールドは `contract.violation`）で拒否し、その場合は 1 件も書き換えません。入れ子は 1,000 段までで、超えると `value.too_deep` になります。

### `muton.toml`（[toml.mtn](../std/muton/toml.mtn)）/ `muton.yaml`（[yaml.mtn](../std/muton/yaml.mtn)）（`v0.4.1`）
`muton.json` と同じ使い方で、オブジェクト空間と TOML / YAML の文字列を相互に変換します。

- **提供 `func<T : Serializable>`**: `to_toml` / `load_toml(text)`、`to_yaml` / `load_yaml(text)`
- 書式の誤りと、その形式で表せない値は `value.invalid_format`（行番号付き）。宣言した型と違う値は `type.mismatch` で、1 件も書き換えません。
- **整数と小数を区別する形式なので、JSON の特例はありません。** `rate: 1` は `float` のメンバーに入らず、`rate: 1.0` と書く必要があります。
- **TOML**: `null` が無いため、`muton.json.NULL` を含むと書き出せません。一番上はオブジェクトに限ります。日時は文字列として読みます。
- **YAML**: 1 つの文書だけを読みます（`---` で区切った 2 つ目はエラー）。アンカーと `<<` は展開し、`null` は `muton.json.NULL` になります。独自のタグと重複したキーはエラーです。展開後の値は 100 万個まで、`[` と `{` の入れ子は 255 段までです。
- コメントと書式は保ちません。読み込んで書き出すと失われます。

### `muton.streamable`（[streamable.mtn](../std/muton/streamable.mtn)）
任意のオブジェクト空間をストリーム演算子（`<<` / `>>`）の受け手として扱うための標準契約を提供します。

- **契約**:
  - `Streamable { func write(val); }`
  - `ReadableStream { func read; func is_eof; }`
- **提供 `func<T : Streamable>`**: `write_to(val)`
- `func write(v)` を定義したオブジェクトは、`obj << a << b;`（左辺ストリーム自身を返却）や `val >> obj >> stdout;`（`val` を素通し / tee）のようにストリーム・パイプライン演算子へ直接接続できます（変数宣言 `var x << ...` には適用されません）。

### `muton.test`（`v1.0.0` 整備予定 — 検証・テストライブラリ）
実運用コードへの検証構文の誤用・混入を防ぐため、`assert` / `fail` は言語コアに持たず、第 0 層 `.mtn` ライブラリとして `muton.test` に完全分離します（[ADR-010](design-decisions.md)）。各アサーション関数（`assert`, `assert_eq`, `fail` 等）は通常の `.mtn` コードとして `if (...) { bail ...; }` で実装します。

---

## 2. 第 3 層：Rust ネイティブ高速ライブラリ

### `muton.stdio` / `muton.io.console`
- ストリーム：`stdout << expr`, `stderr << expr`, `val >> stdout`（素通し）, `stdin >> stdout`, `endl`
- メッセージ（[ADR-011](design-decisions.md)）：
  - `stdin:read_line` — 改行文字を含む 1 行 `string` を返す。EOF 到達時は空文字列 `""`（`muton.str.EOF`）を返す。
  - `stdin:is_eof` — 入力終端に到達しているかを `bool` で返す。
  - `stdin:lines` — 入力の残り全行を改行付き `string` の `array` として返す（`foreach (var line in stdin:lines)` 対応）。

### `muton.fs`
外部 I/O であり、ロールバック時には取り消されません（[ADR-019](design-decisions.md)）。
- **判定**: `exists(path) -> bool`, `is_file(path) -> bool`, `is_dir(path) -> bool`
- **読み書き**: `read(path) -> string`, `read_bytes(path) -> byte[]`（`v0.4.1`。UTF-8 でないファイルも読める）, `write(path, content) -> bool`, `write_atomic(path, content) -> bool`（同一ディレクトリの一時ファイル書き込み＋`sync_all`＋`rename`＋親ディレクトリの同期。既存ファイルの権限と、可能なら所有者を引き継ぐ。シンボリックリンクはリンクのまま残し、リンク先を置き換える。通常のファイル以外は `io.error`）。`content` は `string`（UTF-8 で書く）か `byte[]`（`v0.4.1`）
- **追記・情報（`v0.4.1`）**: `append(path, content) -> bool`（無ければ作る。1 回の呼び出しを 1 回の追記として書くので、複数のプロセスから追記しても互いの行を消さない）, `size(path) -> integer`（バイト数。通常のファイルだけ）, `modified(path) -> integer`（更新時刻。`muton.time:now` と同じ UNIX 秒）
- **ディレクトリ・操作**: `mkdir_all(path) -> bool`, `list_dir(path) -> array`（ソート済みエントリ名一覧）, `rename(from, to) -> bool`, `remove(path) -> bool`, `remove_dir_all(path) -> bool`
- **エラーコード**: `io.not_found` / `io.permission_denied` / `io.already_exists` / `io.error`

### `muton.bytes`（`v0.4.1`、`byte[]` の変換 — [muton-script.md 4.3](muton-script.md)）
- **文字列**: `from_utf8(text) -> byte[]`, `to_utf8(bytes) -> string`（UTF-8 として正しくなければ `value.invalid_utf8`。置き換え文字で埋めない）, `from_hex(text) -> byte[]`, `to_hex(bytes) -> string`（小文字）
- **配列**: `to_array(bytes) -> array`（`integer` の配列）。逆は `xs:byte[]` と書く
- **加工**: `concat(a, b) -> byte[]`, `slice(bytes, start, end) -> byte[]`（`end` は含まない。範囲外は `value.out_of_range`）

### `muton.compress`（`v0.4.1`、`byte[]` から `byte[]` へ）
- **圧縮**: `gzip(bytes)`, `zlib(bytes)`。時刻を入れないので、同じ入力からは同じ結果になる
- **展開**: `gunzip(bytes)`, `unzlib(bytes)`。展開後が 256 MiB を超えると `value.out_of_range` で止まる（小さな圧縮データでメモリを使い切らせないため）。上限を変えるには `gunzip_with(bytes, max_bytes)`, `unzlib_with(bytes, max_bytes)`
- 壊れたデータ・途中で切れたデータは `value.invalid_format`

```mutons
import muton.fs;
import muton.bytes;
import muton.compress;
var text = muton.fs:read_bytes("log.gz") >> muton.compress:gunzip >> muton.bytes:to_utf8;
```

### `muton.csv`（`v0.4.1`、RFC 4180）
- `parse(text) -> array`（行の配列。欄はすべて `string`）, `format(rows) -> string`（改行は LF。区切り文字・引用符・改行を含む欄だけを引用符で囲む）
- 区切り文字を変えるには `parse_with(text, delimiter)`, `format_with(rows, delimiter)`（1 文字）
- 引用符が閉じていないなどの誤りは `value.invalid_format`（行番号付き）。見出しの行は特別扱いしない

### `muton.random`（`v0.4.1`、OS の乱数）
- `uuid() -> string`（UUID v4）, `integer(min, max) -> integer`（両端を含む。`min > max` は `value.out_of_range`）, `float() -> float`（0 以上 1 未満）
- 種（seed）は指定できず、同じ並びは再現できない

### `muton.script`（`v0.4.1` — [ADR-029](design-decisions.md)）
- `exit(code)`: スクリプトを終了コード `code`（0〜255）で終える。それまでの変更は確定し、`try` / `recover` では捕まらず、後に書いた `{}` は動かない。取り消して止めたいときは `bail` を使う。終わるのはこのスクリプトだけで、エンジンは止めない（エンジンを止めるのは `mutonse:shutdown`）

### `muton.path`（純粋パス操作・I/O なし）
- `join(base, child) -> string`, `join_all(parts_array) -> string`
- `parent(path) -> string`, `file_name(path) -> string`, `stem(path) -> string`, `extension(path) -> string`（該当なしは `""`）
- `is_abs(path) -> bool`, `normalize(path) -> string`（`.` / `..` を字句解決）

### `muton.str`（`crates/muton-str` — SIMD・キャッシュ正規表現）
Perl のテキスト処理に匹敵する速度を目指した線形時間 $O(n)$ 正規表現＋文字列ライブラリ（`>>` スレッドファースト対応）。

- **定数**: `EOF`（`""` — ストリーム終端判定用）
- **単項**: `trim(s)`, `upper(s)`, `lower(s)`, `len(s)`, `lines(s)`
- **検索・分割・結合**: `split(s, delim)`, `join(arr, delim)`, `contains(s, needle)`, `starts_with(s, pre)`, `ends_with(s, suf)`, `replace(s, from, to)`, `slice(s, start, end)`
- **フォーマット（[ADR-021](design-decisions.md)）**: `format(args_array, template)`（配列第 1 引数・`{}` / `{0}` / `{:.2f}` / `{:04d}` / `{{` `}}`。`{}` と `{0}` の混在は Python の `str.format` と同じくエラー）, `format_num(val, spec)`, `pad_left(s, width, fill)`, `pad_right(s, width, fill)`
- **正規表現（コンパイル済みキャッシュ）**: `match(s, pat)`, `replace_re(s, pat, rep)`, `split_re(s, pat)`, `find_all(s, pat)`, `captures(s, pat)`

### `muton.array`（第 3 層ネイティブ高階操作 — [ADR-021](design-decisions.md)）
`>>` パイプラインを途切れさせずに配列を変換する固定長引数の値ベース関数群です（対象配列が第 1 引数。`Streamable` 等の契約は不要）。渡したラムダ・名前付き `func` の副作用は呼び出し元ブロックの依存解析に合算され、`bail` / `recover` / `>> recover` がそのまま伝搬します。

- **変換・集計**: `map(arr, f)`, `filter(arr, pred)`, `reduce(arr, init, f)`, `sort_by(arr, key_fn)`, `sort(arr)`, `sort_by_desc(arr, key_fn)`, `sort_desc(arr)`（いずれも安定ソート。`sort_by` → `reverse` の降順は同じキーの順番が逆になる）, `reverse(arr)`, `each(arr, f)`, `any(arr, pred)`, `all(arr, pred)`, `find(arr, pred)`（未発見時は `array.not_found`）
- **渡せる関数**: ラムダ式とトップレベルの名前付き `func`。バウンダリーの中の `func`（`log.bump`）は渡せない。`func bump_log(x) { return log:bump(x); }` のように包んで渡す（ADR-021 2.5）。
- **添字走査**: `map_indexed(arr, f)`, `filter_indexed(arr, pred)`, `each_indexed(arr, f)`, `enumerate(arr)`（`[[0, v0], [1, v1], ...]`）

### `muton.math`（`crates/muton-math` — 数値・統計・ベクトル）
- **定数（大文字）**: `PI`, `E`, `TAU`
- **スカラー**: `abs`, `floor`, `ceil`, `round`, `trunc`, `sign`, `sqrt`, `cbrt`, `exp`, `ln`, `log10`, `log2`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh`, `tanh`, `deg`, `rad`, `pow`, `min`, `max`, `clamp`
- **整数・ビット演算**: `gcd(a, b)`, `lcm(a, b)`, `factorial(n)`, `bit_not(a)`, `bit_and(a, b)`, `bit_or(a, b)`, `bit_xor(a, b)`（[ADR-007](design-decisions.md)・[ADR-013](design-decisions.md)）
- **配列統計・ベクトル**: `sum(xs)`, `mean(xs)`, `median(xs)`, `variance(xs)`, `stddev(xs)`, `min_all(xs)`, `max_all(xs)`, `dot(a, b)`
- **拡張予定（`v0.6.0`）**: 追加ビット操作（`bit_test`, `popcount`, `leading_zeros`, `trailing_zeros`）、行列演算・統計拡充

### `muton.time`（UTC カレンダー・タイムスタンプ — 固定長引数統一・[ADR-012](design-decisions.md)）
- **取得**: `now`, `now_ms`
- **変換・生成**: `iso(ts)`, `date(ts)`, `parse_iso(str)`, `make_date(y, m, d)`, `make(y, m, d, h, mi, s)`（現在時刻の整形は `muton.time:now >> muton.time:iso` のようにパイプラインで連結）
- **要素分解**: `year(ts)`, `month(ts)`, `day(ts)`, `hour(ts)`, `minute(ts)`, `second(ts)`, `weekday(ts)`, `weekday_name(ts)`
- **演算・待機**: `add_days(ts, d)`, `add_hours(ts, h)`, `add_secs(ts, s)`, `diff_secs(a, b)`, `sleep_ms(ms)`

### `muton.env`（読み取り専用 OS 環境バウンダリー）
`muton.env["PATH"]` のようなブラケットアクセスや `muton.collection` の `Dictionary` 契約（`has`, `get`, `get_or`, `keys`）に対応しています（書き込み・削除は Fail-Fast で拒否）。

- **環境変数**: `get(key)`, `get_or(key, fallback)`, `has(key)`, `keys`
- **プロセス／OS**: `cwd`, `os`, `arch`, `args`, `pid`

### `muton.http`（最小 HTTP/1.1 クライアント・結果分類 — [ADR-023](design-decisions.md)）
外部通信の「成功」「確定失敗」「結果不明」を `err.code` / `err.retryable` で区別する第 3 層ネイティブライブラリです（固定長引数・`http://` 対応、TLS/`https://` は `v0.8.0` 予定）。

- **リクエスト**: `get(url, timeout_ms)`, `post(url, body, timeout_ms)`, `status(url, timeout_ms)`, `request(method, url, body, timeout_ms)`, `request_with_headers(method, url, headers, body, timeout_ms)`（`v0.4.1`）
  - `headers` は `[["X-Request-Id", id], ["Content-Type", "application/json"]]` のような名前と値の配列。改行などの制御文字を含むものと、`muton.http` が自分で付ける `Host`・`Connection`・`Content-Length`・`Transfer-Encoding`・`Expect` は、送る前に `net.protocol_error` で拒否する
- **結果判定補助**: `is_unknown_outcome(err_code)`（`"net.timeout"`, `"net.response_lost"`, `"net.cancelled"` で `true`）
- **期限**: `timeout_ms` は接続から本文の受信完了までの合計時間。`muton.net:within` の中では、残り時間と短いほうが使われる
- **エラー分類**: 未到達 `net.unreachable`・接続タイムアウト `net.connect_timeout`（`retryable: true`）／ 送信後タイムアウト `net.timeout`・応答途絶 `net.response_lost`（`retryable: true`、結果不明）・キャンセル `net.cancelled`（`retryable: false`、結果不明）／ 非 `2xx` 応答 `http.status`・gRPC `ok: false` `remote.error`（`retryable: true`、確定失敗）

### `muton.net`（通信の期限 — [ADR-024](design-decisions.md)、`v0.3.1`）
- **`within(ms, f)`**: 引数のない関数 `f` を実行して、その戻り値を返す。`f` の実行中に行う通信（gRPC プラグイン・リモートの呼び出しと `muton.http`）は、合わせて `ms` ミリ秒以内に終わらなければ `net.timeout`（接続前なら `net.connect_timeout`）で止まる。
  - `f` から呼んだ `func` の中の通信にも効く。入れ子にした場合や、`muton.http` の `timeout_ms`・`MUTON_CALL_TIMEOUT_MS` と重なる場合は、最も短いものが効く。
  - 外側の `retry(N)` は、期限切れの通信を再試行する。応答待ち中に切れた通信（`net.timeout`）は相手が処理済みのことがあり、二重に実行されうる（[ADR-023](design-decisions.md) 2.1）。同じ試行で先に成功した通信も再送されるので、避けたいときは `retry` を分ける（[ADR-024](design-decisions.md) 4 章）。
  - 止めるのは通信の待ち時間だけで、`f` の中の計算は打ち切らない。

```muton
import muton.net;
import ext.curl;

var url = "https://example.com/pay";
var body = "100";
try {
    var res = muton.net:within(5000, func [url, body]() {
        return ext.curl:post(url, body);
    });
    stdout << res;
} recover (e) {
    stdout << e.code;   // 間に合わなければ net.timeout（結果不明）
}
```

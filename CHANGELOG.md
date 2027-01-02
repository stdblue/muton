# Changelog

> [!WARNING]
> **ver. 0.x 系は破壊的な変更を含みます。** 安定版（v1.0.0）到達までは仕様・API が変更される可能性があるため、常に最新バージョンをご利用ください。

## v0.4.1 — 外部のデータ形式をそのまま読み書きできる

### 新機能
- **バイトの型 `byte` とバイト列の型 `byte[]`**（[ADR-028](docs/design-decisions.md)、うぇね決定 2027-01-02）: `array<byte>` と `bytes` は `byte[]` の別の書き方です。変換は `1:byte`、`[1, 2]:byte[]` のように必ず明示します。使い方は [言語仕様 4.3](docs/muton-script.md) にまとめました。
- **バイナリと圧縮**: `muton.fs:read_bytes` で UTF-8 でないファイルも読め、`write` / `write_atomic` は `byte[]` も書けます。`muton.compress` は gzip と zlib、`muton.bytes` は UTF-8・16 進との変換です。
- **CSV / TOML / YAML**: `muton.csv`、`muton.toml`、`muton.yaml`。
- **`muton.script:exit(code)`**（Issue #38、[ADR-029](docs/design-decisions.md)）: スクリプトを任意の終了コードで終えます。エンジンは止めません。
- **`muton.fs:append` / `size` / `modified`**: 複数のプロセスから追記しても、互いの行を消しません。
- **`muton.random`**: `uuid` / `integer(min, max)` / `float`。
- **`muton.http:request_with_headers`**: 任意のヘッダーを付けて送れます。
- **`--history-limit <n>`**（`repl`・`muton_se`、設定ファイルでは `history_limit`）: Undo 履歴の上限を変えます。`0` は無制限です。

### 破壊的変更（Breaking Changes）
- **`byte` が予約語になりました。** `var byte = 1;` は構文エラーです。メンバー名（`o.byte`）は使えます。
- **型の位置に書いた `byte` と `bytes` が検査されるようになりました。** これまでは知らない型名として素通りしていました。
- **ファイル直下の型宣言が、別の `{}`・`func`・REPL の次の行・再起動後でも効きます。** `var n:integer = 0; { n = "a"; }` は `type.mismatch` で止まります。これまでは黙って別の型が入っていました。
- **知らない種類の値を通信で受け取るとエラーになります。** これまでは値なしになっていました。`ValueProto` の `kind` を空のまま返す自作プラグインは、`null_val` を入れてください。
- **Rust API**: `mesh::proto_to_value` は `Result` を返します。自作の gRPC プラグインは直す必要があります。
- `byte` / `byte[]` を含む状態ファイルは、`v0.4.0` では読めません（黙って失わず、エラーで止まります）。含まなければ今までどおり読めます。

### セキュリティ
- **`CallMessage` RPC でも、管理操作に管理トークンを必須にしました。** これまでは確認が抜けていました。`muton_se --listen <host:port>` で他のマシンから届く場所に公開している場合は、更新してください。
- トークンなしの `CallMessage` は、スクリプトの `func` の呼び出しと、公開データへの組み込みメッセージだけを受け付けます。範囲は [エンジン仕様 9 章](docs/mutonse.md) にまとめました。公開オブジェクトの共有と `func` の呼び出しは今までどおりです。
- **影響**: `private` のバウンダリーの `func` は、仕様どおり他のエンジンから呼べなくなります。他のエンジンにマウントしたプラグインを、そのエンジン経由で呼ぶこともできません。プラグインには直接接続してください。
- `muton-plugin-mcp` は管理トークンを自動で読み込みます。別のマシンや別のユーザーのエンジンへ接続するときは `--token` か `MUTON_ADMIN_TOKEN` で渡してください。

### 不具合修正
- 失敗した `muton_cli run --state` が、確定済みの `{}` の変更も保存しない不具合を直しました。
- `muton.json` の配列内オブジェクトにある `1.0` が、読み書きで `1` に変わることがある不具合を直しました。

## v0.4.0 — 再起動しても、同じ守りで続けられる

### 新機能
- **状態ファイルが `func`・`const`・型・契約・freeze・`strict` も保存する**（[ADR-026](docs/design-decisions.md)、うぇね決定 2027-01-01）: `--state` で再起動しても、`store:bump()` がそのまま呼べ、`const` は書き換えられず、型の違う値は入りません。ファイル直下の文は再実行しません。`v0.3.x` の状態ファイルも読めます。

- **強制終了しても壊れない保存**（[ADR-027](docs/design-decisions.md)）: 状態ファイルにチェックサムを付け、元のファイルを消さずに置き換えます。保存の途中で止まっても、前の状態か新しい状態のどちらかが残ります。
- **`muton_cli run --oneshot <file>`**（ADR-027）: ファイル直下の一時状態を、成功しても失敗しても終了時に消します。`--attach` と組み合わせると、常駐エンジンの側で片付けます。
- **`:dispose <path>`**（ADR-027）: 名前付きバウンダリーを、値・属性・`func` ごと廃棄します。`:undo` で戻せ、同じ名前で作り直すこともできます。
- **`muton_se` が `SIGTERM` でも保存して終わります。** systemd やコンテナの通常の停止で状態を失いません。Windows ではコンソールを閉じる操作とシステムの終了も対象です。
- **メモリ使用量の削減**: ブロックごとに変数全体を複製しなくなりました。変数 4 万個とブロック 300 個のスクリプトで、最大 1,773 MB から 119 MB に減りました。

### 破壊的変更（Breaking Changes）
- **Undo 履歴は既定で 100 件まで**（ADR-027）: 90 件で警告し、超えると古いものから消えます。REPL 以外の実行は履歴を作りません。
- **`:undo` / `:redo` は、ファイルの実行や `run --attach` で確定した変更を戻しません。** 他のエンジンから複製された変更も同じです。
- **状態ファイルを復元できないと起動しません。** 終了コード `1` で止まり、ファイルには触れません。これまでは警告だけを出して空の状態で動いていました。空で始めるときは `--no-state` を使ってください。
- **`const` と freeze が再起動後も効きます。** 2 回目の実行で `const` を違う値で宣言すると `access.readonly` で止まります。同じ値なら通ります。時刻のように毎回変わる値は `var` で宣言してください。
- **宣言済みのメンバーを、違う値の `const` や、今の値と合わない型で宣言し直すとエラーになります。** これまでは黙って古い値が残っていました。
- **取り込んだスクリプト（`warding name "path";`）の `const` も書き換えられなくなりました。** これまでは取り込む側から書き換えられました。

### 不具合修正
- 入れ子が 49 段前後を超える配列が 1 つでもあると、状態ファイル全体を読み戻せない不具合を直しました。`:serialize("binary")` も同じです。
- 名前のないスクリプトが、再起動後に前回の `script_1` の変数と混ざる不具合を直しました。
- `loop` の中の `const` が 2 周目でエラーになる不具合と、終わった `loop` の `const` が次の `loop` の同じ名前を妨げる不具合を直しました。

## v0.3.2 — ファイルとパスの操作を増やし、JSON の配列内オブジェクトを保つ

### 新機能
- **`muton.fs` の拡充**（PR #61）: `is_file` / `is_dir` / `write_atomic` / `mkdir_all` / `list_dir` / `rename` / `remove` / `remove_dir_all` を追加しました。失敗の `err.code` に `io.permission_denied` と `io.already_exists` が増えました。
  - `write_atomic` は、途中で止まっても半端な内容を残しません。元のファイルの権限を引き継ぎ、シンボリックリンクはリンクのまま残してリンク先を置き換えます。
- **`muton.path`**（PR #61）: `join` / `join_all` / `parent` / `file_name` / `stem` / `extension` / `is_abs` / `normalize`。ファイルには触れません。

### 破壊的変更（Breaking Changes）
- **`:restore` / `load_json` が型宣言を守る**: 宣言した型（`var k:integer`、契約のフィールド）と違う値が来ると `type.mismatch` / `contract.violation` で止まり、1 件も書き換えません。これまでは黙って別の型が入っていました。ただし JSON の整数だけは、`float` のメンバーに入ります（`1` は `1.0` になる）。JSON が整数と小数を区別しないための特例で、`:serialize` で作ったデータの `:restore` や代入では認めません。
- **入れ子の上限**（Issue #64、#65）: 深い入れ子で処理系ごと異常終了していたため、上限を設けました。
  - 配列と JSON・`:restore` のデータは 1,000 段まで。超えると `recover` できるエラー `value.too_deep` になります。
  - スクリプトの入れ子は 200 段、1 つの式でつなげる演算子・メッセージは 1,000 個まで。超えると構文エラーになります。
- **JSON の特別なキー**: `.` を含むキーは入れ子に変わらず、そのままのキーになります。`{"a.b":1}` は `o["a.b"]` で読みます（`o.a.b` では読めません）。

### 不具合修正
- JSON の `"."` と空文字のキーが黙って消え、`=` や改行を含むキーで読み込みが止まる不具合を直しました。`:serialize` / `:restore` でも保たれます。
- JSON の `\ud83d\ude00` のような 2 つ組の文字（絵文字など）が黙って消える不具合を直しました。組になっていないものはエラーです。
- 長い文字列を含む JSON の読み込みが、長さの 2 乗に比例して遅くなる不具合を直しました。

### 変更
- **JSON の往復で形が変わらない**（PR #62、KNOWN_ISSUES #29）: 配列の中のオブジェクトと空オブジェクト `{}` が、`load_json` → `to_json` でオブジェクトのまま戻ります。これまで配列の中のオブジェクトは文字列になっていました。
  - 要素を文字列として使うと、これまでどおり JSON の文字列に見えます。文字列として書き出したいときは `o.rows[0]:string` にしてください。
- `muton.fs` の `exists` / `read` / `write` は、引数の個数が違うと `call.arity_mismatch` で止まります（PR #61）。

## v0.3.1 — 外部通信の失敗を区別する・失敗の範囲を `{}` に合わせる（ADR-023〜025）

v0.2.5 の上に、ロードマップの v0.3.0（外部通信に失敗しても何が起きたかを区別できる）と v0.3.1（通信の期限、失敗の範囲）をまとめて出すリリースです。v0.3.0 は単独ではリリースしていません。

### 破壊的変更（Breaking Changes）
- **捕捉されない失敗は、その `{}` と、それを待つ `{}` だけを止める**（[ADR-025](docs/design-decisions.md)、うぇね決定 2026-12-31、PR #57）: 無関係な `{}` は必ず最後まで動き、変更も確定します。これまでは、失敗した時点でまだ始まっていない `{}` がすべて止まり、無関係な `{}` が動くかどうかが失敗の時期で変わっていました。
  - ファイル直下の `if (...) { bail; }` は、後ろに並ぶ無関係な `{}` を止めません。一緒に止めたい処理は同じ `{}` に入れてください: `{ if (!ok) { bail 1, "中止"; } deploy(); }`
  - 複数の `{}` が失敗すると、エラーを書いた順にすべて表示します。終了コードは `1` のままです。
- **`retry(N)` が通信の失敗を再試行する**（[ADR-023](docs/design-decisions.md)、うぇね決定 2026-12-31、PR #54〜#56）: これまで通信の失敗は 1 回で止まっていました。接続できない・応答がない・応答の途中で切れた・相手が失敗を返した場合に、書いたとおり `N` 回まで送ります。
  - **応答がなかった通信も再送するので、相手側で同じ処理が二重に実行されることがあります。** 困る通信は `retry` に入れず、`try` で受けて `muton.http:is_unknown_outcome(e.code)` で判定してください。
  - 不正な応答（`net.protocol_error`）・キャンセル（`net.cancelled`）・`bail`・型や計算や契約のエラーは、これまでどおり 1 回で止まります。
- **通信の失敗の `err.code` が変わる**（ADR-023）: プラグインやリモートの呼び出しの失敗は、すべて `runtime.error` でした。原因ごとに `net.unreachable`・`net.connect_timeout`・`net.timeout`・`net.response_lost`・`net.cancelled`・`remote.error` になります。
- **応答しない相手を待ち続けない**（ADR-023、PR #55）: プラグインやリモートの呼び出し中は 10 秒ごとに相手の生存を確認し、20 秒応答がなければ `net.response_lost` にします。相手が生きている間は、処理が長くても待ちます。
- **Rust API**: `call_remote_message` / `call_remote_message_blocking` のエラーが `String` から `RuntimeError` に変わりました。複数の `{}` が失敗したときの `EngineError::Blocks` と、`ScheduleResult.errors` を追加しました。

### 新機能
- **`muton.http`**（ADR-023、PR #54）: `curl` なしで使える HTTP/1.1 クライアントです。`get` / `post` / `status` / `request` / `is_unknown_outcome`。`https://` は未対応です（`v0.8.0` 予定）。
- **`muton.net:within(ms, f)`**（[ADR-024](docs/design-decisions.md)、PR #56）: 渡した関数の中の通信すべてに、合計の期限をかけます。計算は打ち切りません。
- **環境変数 `MUTON_CALL_TIMEOUT_MS`**（ADR-023、PR #55）: プラグインやリモートの呼び出し 1 回の上限（ミリ秒）です。未設定と `0` は上限なしです。

### 改善
- `func` 呼び出しごとの名前表の複製とメモリ確保を減らしました（PR #53）。

### 予定の変更
- CSV / TOML / YAML の読み書きは、`v0.3.0` から `v0.4.0` に移しました。

### 試験
- 模擬サーバーを相手に、通信の失敗をスクリプトから確かめるゴールデンテストを追加しました（`tests/functional/network/`）。プラグインやリモートの呼び出しの失敗は、Rust の統合テスト（`v030_transport_failures`）で確かめています。

## v0.2.5 — 安定化パッチ（`KNOWN_ISSUES #30`, `#32`〜`#35` 解消）

v0.2.4 の上に、言語機能の棚卸しで見つかっていた小規模な既知障害 5 件（PR #51）を解消する安定化パッチです。

### 不具合修正・改善
- **空バウンダリーへの添字代入・`func` 内代入を修正**（`KNOWN_ISSUES #30`）: `o { }` の後の `o["b"] = 3;` および `func` 内の `o.b = 5;` が `declared_boundaries` を認識できずに失敗していた問題を修正しました。
- **配列への `:count` / `muton.collection:size` を修正**（`KNOWN_ISSUES #32`）: `1` ではなく要素数を返すようにしました（リテラル配列 `[...]:count` も対応）。
- **バウンダリー内 `func` からの兄弟 `func` 短縮呼び出しに対応**（`KNOWN_ISSUES #33`、案 A）: 変数と同じ解決順で同じバウンダリーのメンバー `func` を優先解決し、Block IR でも副作用を追跡します（`docs/muton-script.md` 5.4 節に明記）。
- **入れ子の名前付き `func` 宣言のエラー文を修正**（`KNOWN_ISSUES #34`）: ラムダの配置制限エラーと取り違えず、`nested named 'func' declarations are not allowed inside a block or function` を返すようにしました。
- **型を宣言したバウンダリーメンバーへの宣言外からの別型代入を禁止**（`KNOWN_ISSUES #35`）: `a { var s:string = ""; }` に対し、`a.s = 1;` やバウンダリー内 `func` からの `s = 1;` も `type.mismatch` で止めるようにしました（`FuncRegistry.member_type_constraints`、`:delete` 規則は維持）。

### 試験
- ゴールデンテストの既知 FAIL は 7 件 → **2 件**（将来版 `#20`、JSON 拡充待ち `#29`）に減少（171 件中 169 PASS）。
- Rust 単体テスト `v025_nested_func_message_and_sibling_ir`（`muton-lang`）・`v025_stabilization_issues_30_32_33_35`（`mutonse`）を追加（全ワークスペース 142/142 PASS）。

## v0.2.4 — バウンダリー宣言の中の式と文の実行（ADR-022）

v0.2.3 の上に、バウンダリー宣言 `name { ... }` の中に書いた初期値の式と文を実行できるようにし（[ADR-022](docs/design-decisions.md)、PR #49）、同じファイル内での宣言前参照をエラーにするリリースです。

### 破壊的変更（Breaking Changes）
- **バウンダリー宣言の中の式と文を実行する**（[ADR-022](docs/design-decisions.md)、KNOWN_ISSUES #31、うぇね決定 2026-12-20）: `a { var x = base * 2; }` の初期値の式、宣言の中の代入・`if`・ループ・`stdout <<`、開き直し `a { x = 5; }` が、宣言を書いた位置の 1 セルとして実行されます。これまでは初期値が黙って整数 `0` になり（`var s:string = "x" + "y";` も `0`）、文は黙って捨てられていました。`const` のメンバーと `const` バウンダリーは、宣言のセルが終わった時点で書き換え不可になります。
- **宣言より前のバウンダリーの参照を禁止**（ADR-022 2.6、うぇね決定 2026-12-20）: 同じファイルの中で、バウンダリー宣言より前の文がそのバウンダリーを読む・書く・メッセージを送る（func 経由を含む）と、実行を始める前に `name.undefined` で止まります。初期値がリテラルのメンバーも対象です。v0.2.3 までは `stdout << a.x; a { var x = 6; }` が `6` を出力していました。宣言を参照より前に移してください。

### 既知の障害の登録
- 言語機能の棚卸し（develop `5bd02b8`）で見つかった障害を KNOWN_ISSUES #32〜#35 に登録しました（配列の `:count`、バウンダリー内 func から兄弟 func を短い名前で呼べない、入れ子の func 宣言のエラー文、型を宣言したメンバーへの別の型の代入）。

## v0.2.3 — 明示キャプチャ付きラムダ・`muton.array` 高階操作・配列と文字列の計算量改善

v0.2.0 の上に、ロードマップの v0.2.1（キャプチャの規約と構文）、v0.2.2（`>>` パイプラインのままのコレクション変換）、v0.2.3（配列の添字読みと文字列の連結の計算量）をまとめて出すリリースです。v0.2.1・v0.2.2 は単独ではリリースしていません。各版の内容は下の節に分けて記載します。


### 言語表現力（v0.2.1）— 明示キャプチャ付きラムダ式と `Clonable`
外側の変数を、参照を作らずに関数へ持ち込めるようにしました（[ADR-020](docs/design-decisions.md)、[#41](https://github.com/stdblue/muton/issues/41)、[#17](https://github.com/stdblue/muton/issues/17)、roadmap Milestone 1.1）。

#### 破壊的変更（Breaking Changes）
- **バウンダリーの直接代入を禁止**（ADR-012・ADR-020 2.4）: `var copy = opt;` や `copy = opt;` は `contract.violation` になります。複製するときは `var copy = opt:clone;` と書いてください。配列とプリミティブの代入は、これまでどおり値のコピーです。
- **宣言していない名前への `var` なし代入を禁止**（ADR-011・ADR-020 4-3、うぇね決定 2026-12-20、PR #46）: `func f() { y = 3; }`、`{ z = 5; }`、トップレベルの `w = 5;` で `y` などがどこにも宣言されていないと、`name.undefined` になります。これまでは暗黙に変数が作られ、作られた場所によって見えたり見えなかったりしていました。`var y = 3;` と宣言してください。外側に実在する変数の書き換えと、既存バウンダリーへのメンバー追加（`o.b = 2;`）はこれまでどおりです。
- **`func` を式の位置に書けるのは、呼び出しの引数位置だけです**: `var f = func (x) { … };`、`[func (x) { … }]`、`return func (x) { … };` は構文エラーになります。

#### 新機能
- **ラムダ式 `func [cap, opt.port](params) [: T] { … }`**（6da4104）: 関数呼び出し・メッセージ呼び出しの引数位置だけに書けます。
  - `[...]` に書いた変数・メンバーパスは、ラムダ生成時の値スナップショットとして取り込まれます。ラムダ内で書き換えても元の変数は変わりません。
  - キャプチャしていない外側変数を読む・書く・メッセージの対象にすると、`name.undefined` になります。
  - `return` はラムダ自身から抜けます。
  - キャプチャしたパスは生成元ブロックの `[in]` に入ります。そのため、依存辺・`warding` / `unwarded`・`strict var` の規則がそのまま適用されます。
- **名前付き `func` の引数渡しと中継**: `apply(double, 10)` のように渡せます。受け取った仮引数は `f(x)` で呼べ、別の `func` へそのまま渡すこともできます。
- **仮引数で受けた callable のキャプチャ `func [f](x) { … }`**（PR #46、ADR-020 4-1）: 囲む `func` の仮引数で受けた関数を、ラムダに取り込めます。取り込んだ関数も変数や戻り値には入れられません。
- **`:clone` と `muton.clonable`（`Clonable` 契約、`clone_of`）**: `const` / `frozen` なバウンダリーを複製した結果は可変です。`stdin` / `stdout` / `stderr` / `muton.stdio` / `muton.env` / `muton.fs` と `void` は `contract.violation` になります。

#### 不具合修正
- **ラムダ内で、キャプチャしていない外側変数への書き込みが黙って消えていた**（PR #46）: `out.n = x`、`top = 9`、`out["n"] = x` がエラーにならず、元の値も変わっていませんでした。また `out.xs:len` は 0 を返していました。いずれも `name.undefined` で止まるようにしました。

#### 試験
- 完了条件を確かめるゴールデンテストを 12 件追加しました（PR #46）。
  - `tests/concept/capture_*`: スナップショットの分離、RAW / WAR の順序、独立したキャプチャの並列実行、未キャプチャ変数の Fail-Fast。
  - `functional/basic/lambda_forms`・`clone_message`、`functional/concurrency/capture_strict_and_unwarded`。
  - `syntax/lambda_*`: 引数位置の制限。
  - `functional/basic/lambda_capture_callable`（callable のキャプチャ）、`concept/failfast_undeclared_assign`（`var` なし代入の禁止）。

#### 仕様の決定（ADR-020 4 章）
- メッセージセレクタ渡し（`xs:map(:len)` など）は採用しません。ラムダ式で書いてください。

### 言語表現力（v0.2.2）— `muton.array` の高階操作と `muton.str` のフォーマット
`foreach` に書き直さなくても、`>>` パイプラインを途切れさせずに配列を変換・集計・整形できるようにしました（[ADR-021](docs/design-decisions.md)、[#42](https://github.com/stdblue/muton/issues/42)、roadmap Milestone 1.2、cc8e690）。

#### 新機能
- **`muton.array`（第 3 層 Rust ネイティブ）**: `import muton.array;` で使えます。どの関数も対象配列を第 1 引数に取るため、`xs >> muton.array:filter(...) >> muton.array:map(...)` と連鎖できます。新しい配列を返し、元の配列は変えません。
  - 変換・集計: `map(arr, f)`、`filter(arr, pred)`、`reduce(arr, init, f)`（初期値は必須）、`sort_by(arr, key_fn)`、`sort(arr)`、`reverse(arr)`、`each(arr, f)`（元の配列をそのまま返す）、`any(arr, pred)`、`all(arr, pred)`、`find(arr, pred)`。
  - 添字走査: `map_indexed(arr, f)`、`filter_indexed(arr, pred)`、`each_indexed(arr, f)`（コールバックは `f(i, x)`）、`enumerate(arr)`（`[[0, v0], [1, v1], ...]`）。
  - コールバックは先頭から順に 1 回ずつ呼ばれます（並列マップはしません）。`sort` / `sort_by` は昇順の安定ソートです。比較できるのは数値どうし（`integer` と `float` は数値として比較）、文字列どうし、真偽値どうしだけです。
  - 述語が `bool` 以外を返す、`map` のコールバックが値を返さない、比較できない型が混ざる、のいずれも `type.mismatch` で止まります。`find` で見つからないときは `array.not_found` です（コアに `null` が無いため。ADR-011）。
  - 渡したラムダ・名前付き `func` がバウンダリーへ書き込む場合、その書き込みは呼び出し元ブロックの `[out]` に入ります。後続ブロックはその書き込みを待ちます（v0.2.0 の「副作用が分からない呼び出しは独立と見なさない」を維持）。
  - コールバック内の `bail` と型エラーは通常の呼び出しと同じように伝わり、`try` のロールバックと `>> recover`（ADR-007）が使えます。
- **`muton.str` のフォーマット**: `format(args_array, template)`、`format_num(val, spec)`、`pad_left(s, width, fill)`、`pad_right(s, width, fill)`。
  - 可変長引数は使わず（ADR-012）、値は配列で渡します: `[name, 3.14159] >> muton.str:format("{}: {:.2f}")`。
  - `{}`（順番）と `{0}`（位置）、最小の書式指定（`{:.2f}`、`{:04d}` など）、`{{` / `}}` のエスケープに対応します。範囲外の位置、書式と値の不一致、同じテンプレートでの `{}` と `{0}` の混在は止まります。

#### 構文
- `.` の後ろに型キーワード（`array` など）を書けるようにしました。`muton.array` を参照するためです。メンバー名としては `o.string`、`o.array = [1];` のように読み書きでき、JSON のキー `{"string": ...}` も `o.string` で読めます。`var string = ...;` のような宣言は、これまでどおりできません（ADR-021 2.6、うぇね決定 2026-12-20）。

#### 仕様の決定（ADR-021）
- `format` の中で `{}` と `{0}` を混ぜると止まります。Python の `str.format` と同じ挙動です（ADR-021 2.3、うぇね決定 2026-12-20）。
- バウンダリーの中の `func`（`log.bump`）は、callable として渡せません。`name.undefined` で止まり、`err.hint` に回避策（トップレベルの `func` で包む）が出ます（ADR-021 2.5、うぇね決定 2026-12-20）。
- JSON 配列の要素になっているオブジェクトは、JSON 文字列のまま配列に入ります。`to_json` で書き戻すと文字列になる点は既知の障害 #29 として記録し、JSON 対応の拡充時にライブラリで対応します（ADR-021 2.7、うぇね決定 2026-12-20）。
- 配列の変換用に契約（`Streamable` の流用や `Iterable` などの新設）は追加しません。`muton.array` は配列値を受け取る関数群です。
- `func` を省略したアロー構文のラムダ（`(x) => expr`、`[](x) => { ... }`）は採用しません。ラムダの書き方は `func [caps](params) [: T] { ... }` だけです。

#### 試験
- ゴールデンテストを 8 件追加しました。
  - `tests/concept/array_pipeline_seq_equiv`: JSON から読んだ配列の絞り込み・集計・並べ替えを `>>` で書いた結果が、`foreach` で書いた結果と一致する（Milestone 1.2 完了条件）。
  - `tests/concept/array_callback_effect_order`: `map` / `each` / `filter` / `reduce` に渡した関数、ラムダから呼んだ関数、別の関数を経由して渡した関数がバウンダリーへ書き込んでも、後続ブロックがスクリプト順どおりの値を読む（Milestone 1.2 完了条件）。
  - `functional/basic/array_higher_order`、`functional/error_handling/array_callback_recover`、`functional/io_stdlib/str_format`。
  - `syntax/array_pipeline_ok`、`syntax/arrow_lambda_rejected`、`syntax/arrow_lambda_capture_rejected`。

### 配列の降順ソートと不具合修正（v0.2.3）
- **`muton.array:sort_desc(arr)` / `sort_by_desc(arr, key_fn)` を追加**（ADR-021 2.2、うぇね決定 2026-12-20）: 降順の安定ソートです。同じキーの要素は元の順番を保ちます。`sort_by` → `reverse` でも降順になりますが、同じキーの要素の順番が逆になります。
- **空のバウンダリーにメンバーを追加できなかった退行を修正**: v0.2.1 の「宣言していない名前への代入を禁止」で、`o { }` の後の `o.b = 3;` / `var o.b = 3;` が `name.undefined` になっていました（v0.2.0 では通っていました）。宣言されたバウンダリーを実行前に登録するようにしました。空のバウンダリーへの添字代入 `o["b"] = 3;` と func 内の `o.b = 3;` は v0.2.0 から止まっており、既知の障害 #30 として記録しました。
- 試験: `functional/basic/array_sort_desc`、`functional/basic/empty_boundary_member_add`、`functional/error_handling/array_boundary_func_arg` を追加しました。既知の障害の再現スクリプト `functional/io_stdlib/json_array_of_objects`（#29）と `functional/basic/empty_boundary_index_and_func_write`（#30）を、既知 FAIL として登録しました。

### 性能（v0.2.3）
- **配列の添字読みと文字列の連結を、長さに比例しない時間にした**（うぇね決定 2026-12-20）。文字列と配列の中身を `Arc` で共有し、書き込むときだけ複製する（値レベルの書き込み時複製）。文字列の `+=` と、`e` が変数を書き換えない `x = x + e` はその場の追記として実行する。値渡し・ブロックのスナップショット・`try` のロールバックの意味は変えていない（[mutonse.md 2 章](docs/mutonse.md#2-オブジェクトグラフundoredocommit)）。
  - 同じ機械での比較（変更前の develop `4ae58c0` → 変更後）: `array_index_20k` 2.97 秒 → 0.091 秒（対 Perl 297 倍 → 10.8 倍、目標内）、`string_concat_200k` 1.67 秒 → 0.37 秒（対 Perl 113 倍 → 21.8 倍）。`fib30`・`loop_9m` は変わらない。
  - 試験: 保証テスト `tests/concept/cow_no_alias`・`cow_rollback_in_loop`・`cow_block_snapshot`、性能試験 `tests/performance/array_index_40k`・`string_append_400k` を追加。
  - 埋め込み側への影響: `mutonse::Value::String` は `Arc<String>`、`Value::Array` は `Arc<Vec<Value>>` を持つ。値の作成には `Value::str(..)` / `Value::array(..)` を使う（同梱のプラグインは対応済み）。

### 試験
- **Python・Perl との性能比較を追加**（`tests/compare/`、うぇね決定 2026-12-20）。同じ処理を 3 言語で書き、まとんの時間 ÷ 相手の時間が **20 倍以内**を目標にし、ロードマップに新設した `v0.9.0`（性能目標の達成）の完了条件とする。`tests/compare/run.sh` で実行し、CI の性能・負荷ジョブで参考実行する。develop `a24c404` では 4 処理すべて目標未達（`fib30` 対 Python 60 倍、`loop_9m` 対 Perl 58 倍、`array_index_20k` 対 Perl 369 倍など）。配列の添字読みは配列の長さに比例して遅くなる。

## v0.2.0 — 境界・名前解決・`strict var`・ヒープスタック VM・診断強化

v0.1.4 で残っていた v0.2.0 の **P1 / P2 課題をすべて解消** し、コードに書いた境界・エラー規約・並列意味論どおりに動作するリリースです。既知障害の番号は [tests/KNOWN_ISSUES.md](tests/KNOWN_ISSUES.md) の番号です（PR #39 / #40 で `master` にマージ済み）。

### 破壊的変更（Breaking Changes）
- **ブロック／`func` 修飾子 `strict` を廃止し、`strict var` へ移行（ADR-018 / #26、02d0f61）**:
  - `strict { }`・`strict loop { }`・`strict warding { }`・`strict func`・`strict const`・`define strict var` を `ParseError` で拒否。
  - `strict var x = ...;` / `public strict var x = ...;` を実装。`ObjectGraph.strict_paths` と `scheduler.rs` の `build_effective_locks` により、読み書きとも変数単位の排他ロック（親バウンダリーに意図ロック）を保持して別スクリプト間の write skew を防止。
  - 動的アクセス（`obj[key]`）はベースパス配下の既知 `strict` 変数を保守的にロック。`public` / `protected` 短縮名参照は `engine_roots` 経由で所有エンジン変数に正規化。
- **ファイルパス指定 `import "<path>"` を廃止し、スクリプト取り込み構文へ分離（ADR-015 5 章 / #27、5151f2e）**:
  - `warding` / `unwarded <name> "<path>";` を実装（粒度指定必須・契約／公開修飾子不可・ネスト解決は定義ファイル基準）。
  - 再帰的事前検証（`io.not_found`, `include.circular`, `name.collision`, `name.undefined`）と、ヘッダー粒度食い違い警告の `RunOutput.warnings` / `stderr` 出力に対応。
  - `import` はファイル直下のみに制限し、`import` 前の使用を `import.order` で Fail-Fast 化（ADR-003 / #18、107aee0）。
- **REPL `:ls` の既定出力を変更（f05caec, e4f3787）**:
  - `:ls [path]` の既定を「1 階層のみ・子を持つバウンダリーを畳む・値 60 文字切り詰め」に変更（全展開は `-R`、`--depth N`、全文表示は `-l`）。`:count [path]` を新設。

### 新機能・言語コア／ランタイム強化
- **バウンダリー配置・`func` 自由変数の静的解決・名前衝突検出（#23, #24、dfcc63b）**:
  - `public` / `protected` は `mutonse.<engine_id>.<name>`、`public shared` はクラスタ直下 `<name>`、`private` は `mutonse.<engine_id>.<script_id>.<name>` に配置。
  - 定義元の `origin_boundary` に基づく静的自由変数解決と、同一 `//! muton:boundary` 内の衝突検出（`name.collision`）を実装。保証テスト 20 件すべて PASS。
- **ファイルヘッダー `//! muton:warding` / `//! muton:unwarded`（#25、5151f2e）**: 値なしのファイル単位ロック粒度フラグに対応。
- **`import ... as` / `use ... as` 静的エイリアス展開（#18、107aee0）**: ブロック内シャドーイング・エイリアス連鎖・同名衝突チェックを実装。
- **明示的ヒープコールスタック VM への移行（#12、b966a21）**:
  - `executor.rs` の評価器を非再帰ループ `drive` へ置換し、非末尾再帰や動的 `include` 関数を含め OS スタック消費を定数化（`d(1000)` / `d(10000)` が完走）。
  - 安全上限 `MAX_CALL_DEPTH = 16_384` を超過した場合は捕捉可能な `runtime.stack_overflow`（`retryable = false`）を返却。
  - 関数フレームのローカル状態退避を `"__arg.".."__arg/"` の prefix range ベースに軽量化し、毎呼び出しの `memory` / `const_paths` / `frozen_paths` 全量クローンを廃止。
- **バウンダリーの関数引数値渡しと仮引数 `contract` 検証（#16 / ADR-012、ae29f07）**:
  - `BoundarySnapshot` による値コピー渡し（エイリアスなし・リレー渡し可）を実装。仮引数の型注釈が契約名なら入口で `verify_contract_against` を実行し、違反時は `contract.violation` で Fail-Fast。
- **ループの固定反復上限撤廃と定期 `yield_now` 統一（#15、17a3dc2）**:
  - トップレベル（100 万回）およびネストループ（10 万回）の固定上限を撤廃し、`LOOP_YIELD_INTERVAL = 1_024` の協調的 `yield_now` に統一（1,000 万回ループが完走）。暴走検出・中断は v0.6.0 対応。

### エラー処理・診断・I/O
- **構造化 `err.code` の付与（#9、f7c4378）**: `executor.rs` / `native.rs` の主要エラーを `math.division_by_zero`, `math.invalid_comparison`, `type.mismatch`, `name.undefined`, `message.ambiguous`, `message.unknown`, `call.arity_mismatch`, `access.readonly`, `io.not_found`, `io.error`, `env.not_found` へ分類。
- **整数オーバーフロー・シフト範囲外の Fail-Fast（#14、82785bf）**: `checked_*` とシフト幅検証により `math.overflow`（`retryable = false`）で即時停止。
- **`stdout` / `stderr` の即時出力とロールバック時保持（#13 / ADR-019、a9a5f24）**: 書き込みごとに即時出力・フラッシュし、ロールバック時も外部出力を戻さないよう統一。
- **実行時エラーの行・列番号表示と `err.span.line` / `err.span.col` 公開（#11, #22、426b682）**:
  - `RuntimeError` を `RuntimeError at {line}:{col}: {message}` 形式で出力し、`recover (err)` 内で `err.span.line` / `err.span.col` を参照可能化。
  - 未定義関数エラーから AST の `Debug` 表現（`Expr { ... }`）を除去。
- **未捕捉 `bail` の終了コード明確化（#10、e1d3e88）**: 常に終了コード `1`（`err.user_code` とは分離、`:exit(code)` は Issue #38）。

### 不具合修正
- **バウンダリー内の配列初期値保持と `:push` 対応（#17、b3d05ad）**: `IrVarDecl.init_expr` と `eval_const_init_expr` を追加し、`o { var xs = []; }` 等の初期化・型チェックを修正。
- **`func` 内取り込み名前空間の可視性維持と `err_diagnostic_defaults` 更新（#28、f7fa1c4 / PR #39）**: 自動変数 `include` の名前空間が内部 `func` 呼び出し先でも参照・書き戻しされるよう修正し、`tests/run.sh` が `*/fixtures/*` をスキップするよう調整。

### 仕様の追加・変更（ドキュメント）
- **ADR-019: ロールバックはエンジン内の未確定変更だけを戻し、外部 I/O は取り消さない**（def3d31、#8 を仕様どおりに変更）。
- **ADR-015 5 章 / ADR-003 改訂**: 取り込み構文・`import` 位置制限・`use ... as` の細部を確定（882d4c3〜db4a42d）。
- **CI 自動実行**（a0f4702, f7c5570）: GitHub Actions で `cargo test` とゴールデンテストを自動実行。

### 既知の問題
v0.2.0 の P1・P2 課題はすべて解消済みです。[tests/expected-failures.txt](tests/expected-failures.txt) に残るのは将来版の **#20**（2,000 ブロック性能、v0.4.0 CoW + v0.6.0 ワーカープール）のみです。詳細は [tests/KNOWN_ISSUES.md](tests/KNOWN_ISSUES.md) を参照してください。

## v0.1.4 — 依存追跡の健全化（ブロック間の RAW / WAR / WAW 依存・ループ / `func` の副作用収集）

v0.1.3 で見つかった「並列化したブロックの結果が逐次実行と一致しない」障害（データ消失・順序の非決定）をコード側で解消したリリースです。既知障害の番号は [tests/KNOWN_ISSUES.md](tests/KNOWN_ISSUES.md) の番号です（`Closes #n` は GitHub の Issue 番号）。

### 不具合修正（依存追跡）
- **宣言済みバウンダリーの正式名解決・`func` / メッセージの副作用解析・RAW / WAW / WAR 依存の構築**（b1d66e5、Closes #24）:
  - Block IR が、ブロックから呼んだ `func`・メッセージの書き込み先を正式名で収集し、読み→書き・書き→読み・書き→書きの依存をソース順の依存辺として張るよう修正。warding された変数に触れるブロックはスクリプト順に逐次実行される。静的に読み取りだけと判定できる呼び出し同士は並列のまま。
  - 解消した既知障害: #1（`func` 経由の副作用がロック外で更新され加算が消える）、#2（WAR の順序が非決定）、#5（`for` / `while` 内の `:push` が消える）、#6（`freeze` 後も書き込みが通る）、#21（warding 変数に触れるブロックの逐次実行規則が未実装）。いずれも再現スクリプトを 100 回実行して全回一致。
- **ネストした `for` / `foreach` / `var` の I/O 収集の網羅化**（4cfa6b1、Closes #26）:
  - ブロック内のループ本体・入れ子の `var` 初期化式が参照・更新する外側変数を `[in]` / `[out]` に収集するよう修正。単純名で `undefined variable` になる問題と、修飾パス（`a.v`）への書き込みが黙って消える問題を解消（既知障害 #3）。
  - ブロック内の `do-while` を実行できるようにした（従来は `nested statement not yet supported inside block body`）。反復上限はブロック内の他のループと同じ 10 万回（既知障害 #15 の対象）。
- **`func` 呼び出しでのスクリプトスコープ自由変数の継承**（d6e2644、Closes #28）:
  - `func` 本体の自由変数（トップレベル変数）を `[in]` に収集し、呼び出し時に参照できるよう修正（既知障害 #4）。
  - 影響: `tests/performance/fib25` が 0.30 秒 → 0.40 秒に低下（`.limit` 1.0 秒以内、原因は未プロファイル）。
- **ファイル指定の `:serialize` / `:restore` の `muton.fs` 依存追跡**（63eabe4、Closes #29）:
  - ファイルへの書き出しと読み込みを `muton.fs` への書き込み・読み取りとして扱い、`restore` が書き出しより先に走る順序逆転を解消（既知障害 #7）。

### 仕様の追加・変更（ドキュメント）
- **名前の配置と解決順**（`docs/muton-script.md` 3 章、PR #27）: ファイル内のバウンダリーはファイルバウンダリー配下に置く、短い名前は「現在のバウンダリー → ファイルバウンダリー → ローカルバウンダリー」の順に解決、`func` の自由変数は定義位置から静的に解決、曖昧な参照は参照側の実行前検証で Fail-Fast、共通メモリ空間（同じ `//! muton:boundary`）での名前衝突は読み込み時エラー。保証テスト `crates/mutonse/src/name_resolution_tests.rs`（20 件、未実装分 11 件は `#[ignore]`、既知障害 #23 #24）。
- **トップレベル変数の寿命**（PR #27）: メモリ空間を形成する変数（トップレベル変数・バウンダリー）はスクリプト終了後も維持する。「スクリプト実行後に解放」の記述を `docs/muton-script.md`・`docs/mutonse.md`・`AGENT.md` から削除。
- **ファイルヘッダー `//! muton:warding` / `//! muton:unwarded`**（値なしフラグ、既定 `warding`。PR #30）: 仕様に追加。**未実装**（既知障害 #25）。
- **ADR-015 5 章: スクリプト取り込みを `warding` / `unwarded` 構文へ分離する再検討**（PR #30）: 問題提起と決定事項を記載。pragma once 相当の要否と取り込みの実行タイミングは未決。
- **ADR-017（提案）: 共有バウンダリーの確定状態と REPL の Undo / Redo 履歴の分離**（f758bf9）。
- **ADR-018: `strict` をブロック修飾子から変数宣言の修飾子へ移す**（PR #31）— **仕様変更（未実装）**:
  - 仕様上はブロック修飾子 `strict { }` を廃止して構文エラーとし、`strict var x = ...;` で宣言した変数に触るブロックが読み書きとも排他ロックする。`strict const` は構文エラー。
  - v0.1.4 の処理系は旧仕様のまま（`strict { }` を受理し、`strict var` は `ParseError`）。既知障害 #26（P2）。
  - `docs/mutonse.md` 4.1 の「Read はロックしない（実行前バージョンを参照）」を「ロック取得後のスナップショットを読む」と依存辺の記述に改めた（これで既知障害 #21 は文書側も含めて解消）。
- **ロードマップ再編**（`docs/roadmap.md`、b285de9・f758bf9）: 各版を「利用者に約束すること」と実現条件で再定義（v0.2.0 コードに書いた境界どおりに動く／v0.3.0 外部通信の失敗の区別／v0.4.0 一台のエンジンに状態を預けられる／v0.6.0 並列化／v0.7.0 同一ホストの複数エンジン協調／v0.8.0 別ノードへの依頼／v1.0.0 長期契約）。
- **設計・コーディング要点** `docs/essential_mustonse.md` を追加（f758bf9）。
- v0.1.3 タグ後に、`AGENT.md`・`README.md`・`examples/*.mtn` などを v0.1.3 仕様（ADR-010〜016）へ同期（2da5678）。

### テスト・資料
- **ゴールデンテスト**（`tests/`、PR #21）: `concept/`・`functional/{basic,concurrency,io_stdlib,error_handling}/`・`syntax/`・`performance/`・`load/`・`redundancy/` に期待出力付きスクリプトを配置し、`tests/run.sh -n N` で複数回実行して判定。`regression/`・`endurance/`・`security/`・`distributed/` は README のみ（専用ランナー待ち）。CI には未組み込み。
- **既知障害と再現スクリプトの対応表** `tests/KNOWN_ISSUES.md`（PR #23・#25・#27・#30・#31）: 障害 #1〜#26 と再現スクリプトの対応、修正ごとの再確認結果、優先度（P1 / P2 / 将来版）を記録。
- **LLM 向け資料**（PR #22）: `llms.txt`、`examples/llm/`（慣用サンプル 12 件と `pending/`）、`docs/llm/good-vs-bad.md`、検証スクリプト `scripts/check-llm-docs.sh`。

### 既知の問題
v0.2.0 で対応予定の障害が残っています。詳細と再現スクリプトは [tests/KNOWN_ISSUES.md](tests/KNOWN_ISSUES.md) の「優先度と対応版」を参照してください。
- P1（v0.2.0）: #23 #24（バウンダリーの配置・`func` 自由変数の解決先）、#8（`try` 内の `fs:write` がロールバック後も残る）、#13（stdout がブロック終了まで出ない）、#9（`err.code` が `runtime.error` に潰れる）、#12（深い再帰で abort）、#14（整数オーバーフローがラップ）、#15（ループの固定上限）。
- P2: #16 #17 #10 #11 #22 #25 #26。
- 将来版: #20（2,000 ブロックで遅い。v0.4.0 + v0.6.0）、#18（`import ... as` など。拡張トラック）。

## v0.1.3 — 言語コア仕様刷新（`bail`・非 `null`・固定長引数・`switch` 拡張・`loop` 意味論・`contract` 拡張）

### 破壊的変更（Breaking Changes）
- **コア `null` の完全廃止と変数初期化の必須化（ADR-011 / #16）**:
  - 言語コアから `null` リテラル・`null` 型を完全に削除し、プリミティブ型を 5 種類（`integer`, `float`, `string`, `bool`, `array`）に純化。`null` は通常識別子として利用可能。
  - 未初期化変数宣言（`var x;` / `var x: T;`）を廃止し、すべての変数宣言で `= <初期値>` を必須化。
  - 値を返さない `func` の内部結果を `Void` として分離し、変数初期化・代入へ使用した場合は `type.mismatch` で Fail-Fast 化。
  - `stdin:read_line` の EOF 戻り値を `null` から空文字列 `""`（定数 `muton.str.EOF`）へ変更。
  - 外部 JSON の `null` 値はコア `null` ではなく `muton.json.NULL` へ隔離（厳格 `:string` 制約では Fail-Fast、`muton.json:or_else(fallback)` / `muton.json:is_null` で境界変換）。
- **`muton.time` の固定長引数統一（ADR-012 / #17）**:
  - `iso(ts)`, `date(ts)`, `year(ts)`〜`weekday_name(ts)` のタイムスタンプ引数を必須 1 引数に統一（現在時刻の整形は `muton.time:now >> muton.time:iso` でパイプライン連結）。
  - `make` を `make_date(y, m, d)`（3 引数）と `make(y, m, d, h, mi, s)`（6 引数）へ分離し、引数過不足は Fail-Fast 化。
- **式中副作用演算子（`++` / `--`）・単項 `~` の廃止（ADR-013 / #18）**:
  - 前置・後置の `++` / `--` および単項 `~` を字句レベルで廃止（`+= 1` / `-= 1` および `muton.math:bit_not` へ統一）。
- **`loop` 内の `define` / `condition` 配置制限と Block IR 一本化（ADR-014 / #19）**:
  - `define` は `loop` ブロック先頭限定（`public` / `protected` / `private` 禁止）、`condition` は `loop` 直下限定へ厳格化。
  - Block IR から `before_loop_condition` / `after_loop_condition` を廃止し、`init` / `body` / `finish` の 3 ブロックへ一本化。
- **未使用型キーワード `accessor` の廃止（ADR-016 / #20）**:
  - `type_keyword` から `accessor` を削除し、通常の識別子として利用可能化。

### 言語・評価系の改善・拡張
- **緊急脱出構文 `bail` と構造化 `err` モデル（ADR-010 / #14）**:
  - 4 形式の終端文 `bail;` / `bail "msg";` / `bail code;` / `bail code, "msg";` を導入（`func` 境界を越えて最も内側の `try` / `retry` / `>> recover` までロールバック伝播）。
  - `recover (err)` を解除不可の読み取り専用バウンダリーへ構造化（`err.code`, `err.user_code`, `err.message`, `err.retryable`, `err.attempts`, `err.boundary`, `err.hint`）。
  - `retry(N)` で `bail` や型・算術・契約エラー等の非一時障害（`err.retryable == false`）が発生した場合は 1 回で打ち切り・ロールバックして `recover` へ直行。
- **ストリーム終端の拡充（ADR-011 / #16）**:
  - `stdin:is_eof`（`ReadableStream` 契約へ `func is_eof;` を追加）、`stdin:lines`（`foreach (var line in stdin:lines)` 対応）、`muton.str.EOF` を追加。
- **ビット論理演算と `switch` 文の拡張（ADR-013 / #18）**:
  - `muton.math` に `bit_not`, `bit_and`, `bit_or`, `bit_xor` を追加。
  - `switch` の `case` ラベルで `const` 定数パス（`qualified_ident`）およびカンマ区切り複数指定に対応し、可変 `var`・型不一致・重複ラベルを事前 Fail-Fast 検証。
- **ループ脱糖・セーフポイント整備（ADR-014 / #19）**:
  - `for` の `continue` 時に更新式（`step`）を自動実行、`do-while` 内の直接 `continue` にコンパイル時警告を出力、ループヘッダへ協調的セーフポイント（`yield`）を単一配置。
- **契約（`contract`）システム拡張（ADR-016 / #20）**:
  - オブジェクト宣言への直接契約付与（`obj : ContractA, ContractB { ... }`）と構築完了時の即時検証（L1・L5 限定）、実行中の必須フィールド `:delete` 禁止・型違反保護（`err.code = "contract.violation"`）を実装。
  - `contract` 内の `const` / `var` 可変性厳格一致、`func` の引数型・戻り値型制約（`func_decl` の戻り値型注釈・実行時検証含む）、およびジェネリクス制約（L1〜L5）との探索範囲分離を実装。
- **設計ドキュメント**: ADR-010〜ADR-016（`docs/design-decisions.md`）および v0.2 ベースライン EBNF（`docs/grammar.ebnf`）を整備。

## v0.1.2 — 構文・演算子優先順位・型変換メッセージ（`:type`）の刷新と厳格化

### 破壊的変更（Breaking Changes）
- スペルミス修正のため、L5 組み込みメッセージおよび `muton.freezable`（`Freezable` 契約）の `:is_freezed` を `:is_frozen` へリネームし、旧 `:is_freezed` を削除 (#8)。
- メモリバウンダリーおよびブロックのロック修飾子を `warding` / `unwarded` に統一し、`object`（バウンダリー宣言・型キーワード両方）・`module`・旧 `ward` キーワードを廃止 (#9)。
- スクリプトおよび第 0 層ライブラリのファイル拡張子を `.mtn` に統一し、`.muton` 拡張子の `import` 探索を廃止 (#10)。
- 数値型表記を整数型 `integer`・浮動小数点型 `float` に統一し、旧 `real` 型キーワードおよびキャスト先・契約型チェックの `"real"` を廃止 (#11)。
- 冗長な `const var` 宣言を廃止し、`const` 単体による定数宣言（`const X = 10;` / `public const X = 10;`）へ統一 (#12)。
- 独自のダッシュコメント `/-- ... --/` を廃止し、`//` および `/* ... */` に統一 (#13)。
- **ストリーム（`<<`）・パイプライン（`>>`）・ビットシフト（`<<<` / `>>>`）の分離と優先順位再編成（ADR-007）**:
  - 整数ビットシフトを 3 文字演算子 `<<<` / `>>>`（複合代入 `<<<=` / `>>>=`）へ分離し、`<<` をストリーム出力専用、`>>` を順方向パイプライン専用へ独立配置（`assign_expr` < `stream_expr` (`<<`) < 論理・比較 < `pipe_expr` (`>>`) < `shift_expr` (`<<<`/`>>>`) < 四則演算）。整数に対する `<<` / `>>` の誤用は Fail-Fast 化。
  - パイプライン `>>` を常に第 1 引数自動挿入（thread-first）へ統一し、レシーバなしメッセージ（`val >> :integer` 等）を追加。`muton.str` および `muton.time:add_*` の引数順を thread-first に統一。
  - `Streamable` への `val >> stream` は戻り値に関わらず入力値 `val` を素通し（tee/tap）するよう統一。
- **`out <<` の廃止と `return` への統一（ADR-007）**:
  - `func` およびパイプライン `recover` ブロックからの返却をすべて `return expr;` に統一し、`out <<` を廃止。関数およびパイプライン `recover` ブロック外での `return` は構文エラー化。
- **C 風前置キャスト廃止・暗黙変換禁止・型変換メッセージ（`:type`）への統一（ADR-008）**:
  - `(integer)x` / `(string)v` 等の C 風前置キャストを廃止し、`target:integer` / `target:string` / `val >> :integer` へ統一（オブジェクト内 `func string` 等による L1 オーバーライド → L5 プリミティブ解決に対応）。
  - 変数宣言・再代入・関数引数・契約の `:T` における暗黙の型変換を禁止（Fail-Fast）。
  - 文字列からの `:integer` / `:float` で暗黙トリムを廃止、`:bool` は `"true"` / `"false"` の厳密パースのみ許可、小数部を含む `float` → `:integer`（例: `3.9:integer`）は情報欠落防止のため Fail-Fast 化。
  - 条件式および論理演算（`if` / `while` / `for` / `condition` / `!` / `&&` / `||`）を `bool` 型のみ厳格化（非 `bool` の truthy 変換は Fail-Fast）。
- **統合共有名前空間のキーワード統一**: `public share` を形容詞修飾子として一貫した **`public shared`** へ統一。

### 言語・評価系の改善・拡張
- **2 進数リテラル**: `0b` / `0B`（アンダースコア区切り対応、例: `0b1010`, `0B_1111_0000`）を追加。
- **`&&` / `||` の短絡評価**: 左辺で結果が確定した場合は右辺を評価しない標準仕様へ修正。
- **数値昇格比較の統一**: 四則演算に加え `==` / `!=` / `<` / `<=` / `>` / `>=` / `switch` で `integer` と `float` の数値昇格比較（`1 == 1.0` および `1 < 1.5` がともに `true`）を統一。
- **末尾カンマと lvalue 制約**: 配列・引数リスト・関数パラメータの末尾カンマを許容し、代入左辺および `++` / `--` の対象をパース段階で lvalue（識別子・メンバー・インデックス）に限定。
- **設計ドキュメント・サンプル**: ADR-007 / ADR-008 / ADR-009（`public shared` Steward モデル＋Rendezvous Hashing 提案）、`muton.math` ビット論理演算拡張計画、および [examples/stream_and_pipeline.mtn](examples/stream_and_pipeline.mtn) を追加。

## v0.1.1 — バウンダリ `:uml`/`:ir`・認証/ランタイム領域分離・グレースフル終了・プロファイル・イベントログ

### 言語・REPL メッセージ統一 (#1)
- `:uml` / `:ir` をバウンダリに対する L5 ビルトインメッセージとして実装（`app:uml;`、`app:uml("object", "plantuml");`、`app:ir;`、`mutonse:ir;`、`<engine_id>:ir;` に対応）。`object` 図は対象バウンダリの実行時 Object Graph から生成。
- `Engine::execute_admin_command` の未知コマンドを `mutonse` バウンダリへのメッセージ実行へフォールバックさせ、ローカル／リモート REPL のコマンドディスパッチを一本化。

### 実行時ユーザー権限・認証基盤（ADR-006 Phase 1）とユーザー別領域分離 (#3)
- `Engine` に起動オーナー（`Principal` / `Role`）および OS CSPRNG 生成の 256-bit 管理 Bearer トークンを保持。
- ユーザー別データ領域（Windows: `%LOCALAPPDATA%\muton\`、Unix: `$HOME/.muton/` `0700`/`0600`）に `run/<id>.token`、`state/<id>.bin`、`profiles/<name>.conf`、`logs/<id>.log` を分離し、複数エンジン起動時の状態ファイル衝突を解消。
- `ExecCommand` / `ExecSnippet` に gRPC メタデータ `authorization: Bearer <token>` 検証を必須化（`RemoteClient` はローカルのトークンファイルを自動読込、`--token` / `MUTON_ADMIN_TOKEN` 指定も可）。
- パーマネント時のシリアライズ先設定（`--state-dir` / `state_dir` / `MUTON_STATE_DIR` / ユーザー別 `<engine_id>.bin`）を追加。

### グレースフル終了・ピア同期・オーナー離脱 (#2)
- `Engine::graceful_shutdown` と `MutonseMesh::LeavePeer` RPC を実装。終了時に `public share` の最新状態を接続中ピアへ `await` フラッシュし、オーナーサービスの `unregister` と離脱通知（相手側からの `mutonse.<peer_id>.*` マウント削除）を行ったうえで状態保存・トークン削除を実行。
- `muton_se` の gRPC リスナーを `serve_with_incoming_shutdown` 化し、`:shutdown` レスポンス返却後に安全にドレイン停止。
- REPL コマンド `:shutdown` および `muton_cli stop [--profile <name>] [<ID>... | --all]` を追加。

### デフォルトプロファイル一本化と `muton_cli` ライフサイクル制御 (#4)
- `--config` を廃止して `--profile <name>`（標準: `default`）に一本化。初回起動時に固有 `engine_id`（`e_xxxx`）を発行し `permanent = false` でプロファイルを自動作成（ワンショット実行で未指定時は作成しない）。
- `muton_cli` が非 `permanent` で起動した `muton_se` は `:quit` / EOF 時に自動でグレースフル終了（`:detach` や `--permanent` で常駐維持可）。
- `muton_cli profiles` を追加し、`muton_cli ps` に `(profile: <name>)` を併記。

### イベントログ・`verbose` / `log_level` 設定 (#5)
- ゼロ依存の構造化イベントロガー（`EventLogger`）を追加し、ライフサイクル・認証失敗/成功・メッシュ連携・管理コマンドをリングバッファ（512 件）および `<user_data_dir>/logs/<engine_id>.log` に記録。
- `muton_se` に `-v` / `--verbose`、`-vv`、`-q` / `--quiet`、`--log-level`、`--log-file` を追加（プロファイルおよび `MUTON_LOG_LEVEL` 対応）。
- REPL コマンド `:logs [N]` および `muton_cli logs [--profile <name>] [-n <count>] [<ID>]`（停止時はローカルログファイルへ自動フォールバック）を追加。

## v0.1.0 — 基本機能セット公開リリース

### 言語・コンパイラ (`muton-lang`)
- ファイルヘッダディレクティブ：`//! muton:version`（バージョン互換検証）、`//! muton:encoding`（`utf-8` / `ascii` / `latin1` デコード）、`//! muton:boundary`（ファイルメモリバウンダリー名指定）
- コア構文：`var`＋任意型ヒント、`const`（解除不可）、数値アンダースコア区切り、`ward`（境界ロック）vs `object`（変数単位ロック）
- 可視性・分散宣言：`private` / `protected` / `public` / `public share`（統合共有名前空間）
- メッセージング・契約：モジュール内 `func`＋独立 `func<T : Contract>` の 2 段階解決、`out <<`、`>>` パイプライン
- 制御構文：`loop` 修飾子＋`while` / `for` / `foreach` / `do-while` / `if` / `switch`（ネスト対応）
- トランザクショナル動的エラー回復：`throw` なしの `try` / `retry(N)` / `>> recover`
- ブロック IR 変換・Promise DAG 構築・UML 自動生成（Object / Sequence / DAG、Mermaid / PlantUML）

### 実行環境・分散メッシュ (`mutonse`)
- Object Graph（Undo / Redo / `commit` / `transact` / `rollback`）および起動時復元・終了時自動保存（Protobuf スナップショット）
- 階層的ロックマネージャ（`warding` / `strict` / `unwarded`）とマルチスレッド Promise DAG スケジューラ
- 統一分散メッシュ：gRPC `MutonseMesh` / `MutonPlugin` 分離、HLC (`u64`) LWW 新旧判定、64bit ETag CAS 競合検知、削除・凍結同期、サービス登録・離脱ゴシップ、切断クリーンアップ
- Wasm プラグイン（`wasmi` + Protobuf ABI / 直接数値呼び出し）
- LLVM JIT バックエンド（`--features llvm-jit` / `inkwell`）

### 標準ライブラリ・プラグイン・CLI
- 第 0 層 `.mtn` 契約ライブラリ：`muton.collection`、`muton.serializable`、`muton.freezable`、`muton.json`
- 第 3 層 Rust 高速ライブラリ：`muton.stdio`、`muton.fs`、`muton.str`（SIMD・キャッシュ正規表現）、`muton.math`（初等関数・統計・ベクトル）、`muton.time`（UTC カレンダー・ISO-8601）、`muton.env`（Dict 互換）
- 外部プラグイン：`muton-plugin-curl`（gRPC HTTP クライアント）、`muton-plugin-mcp`（MCP JSON-RPC 2.0 サーバー）
- CLI / REPL (`muton-cli`)：`repl` / `run` / `parse` / `ir` / `uml`

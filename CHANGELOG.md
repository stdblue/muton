# Changelog

> [!WARNING]
> **ver. 0.x 系は破壊的な変更を含みます。** 安定版（v1.0.0）到達までは仕様・API が変更される可能性があるため、常に最新バージョンをご利用ください。

## 未リリース（v0.2.0 に向けて）

### 試験
- **Python・Perl との性能比較を追加**（`tests/compare/`、うぇね決定 2026-12-20）。同じ処理を 3 言語で書き、まとんの時間 ÷ 相手の時間が **20 倍以内**を目標にする。`tests/compare/run.sh` で実行し、CI の性能・負荷ジョブで参考実行する。develop `a24c404` では 4 処理すべて目標未達（`fib30` 対 Python 60 倍、`loop_9m` 対 Perl 58 倍、`array_index_20k` 対 Perl 369 倍など）。配列の添字読みは配列の長さに比例して遅くなる。

### 対話環境（REPL・`muton_cli attach`）
- **`mutonse:ls` に引数を追加し、`mutonse:count` を新設**（うぇね決定 2026-12-19）。オブジェクト数が膨大になると全件表示の一覧が読めなくなるため。
  - `:ls [path]`: パスで絞り込む。範囲はスクリプト側の `path:ls` と同じ（`path` 自身と `path.*`）。
  - **破壊的変更**: `:ls` の既定を「全パスを値付きで全件表示」から「1 階層だけ表示」に変更。さらに子を持つバウンダリーは `bank.vault/ (2)`（直下の子の数）に畳む。従来と同じ全展開は `:ls -R`、`--depth N` で N 階層まで。
  - 値は既定で 60 文字に切り詰め、改行をエスケープして 1 行に収める。`-l` で全体を表示。
  - `:count [path]`: 配下の値の数を返す（スクリプト側の `path:count` と同じ数え方）。
  - 件数の上限（`--limit` / `--offset`）は入れない。
  - 仕様は `docs/mutonse.md` 2 章。REPL の `:help`、`README.md`、`docs/getting-started.md` を更新。

### 仕様の追加・変更（ドキュメント）
- **ADR-019: ロールバックはエンジン内の未確定変更だけを戻し、外部 I/O は取り消さない**（うぇね決定 2026-12-19）:
  - `try` / `retry` / `>> recover` / `bail` のロールバックは Object Graph 上の未確定変更だけを戻す。ファイル出力・ネットワーク・`stdout` などの外部 I/O は取り消さない。取り消し可能なファイル操作が必要なら拡張機能で提供する。
  - `docs/muton-script.md` 5.5 に「ロールバックの範囲」を追加し、`mutonse.md`・`roadmap.md`・`essential_mustonse.md`・`coding-style.md`・`llms.txt`・`llm/good-vs-bad.md` を更新。
  - 既知障害 #8 は仕様どおりに変更（P1 から外す）。`tests/concept/rollback_external_fs.mtn` の期待値を「ファイルが残る」に変更し、`tests/expected-failures.txt` から削除（114 件中 92 PASS / 22 FAIL）。
- **ADR-015: ファイルパス指定 `import "<path>"` を廃止し、スクリプトの取り込みを `warding` / `unwarded <name> "<path>";` に確定**（うぇね決定 2026-12-19）:
  - 2.1〜2.3 のファイルパス指定部分は取り消し線で残し、方針を変えた理由を 5.5 に記載。
  - 同じファイルを同じ `<name>` で取り込んだら 2 回目は何もしない。別の `<name>` なら別の名前空間でもう一度実行する（pragma once 相当は設けない）。
  - 取り込みは書いた位置の 1 文（ブロック）として実行し、後続のブロックは依存の辺で待つ。構文と名前の検証は ADR-004 どおり実行前にまとめて行い、Fail-Fast。
  - **取り込み構文と `import ... as` / `use ... as`（ADR-003）を v0.2.0 の対象に変更**（破壊的な構文変更は初期の版で済ませる）。roadmap の拡張トラックから移動。`docs/grammar.ebnf` に `include_stmt` を追加し（文を書けるところならどこでも書ける。`func` や `if` の中も可。パスは文字列リテラルのみ、全分岐を実行前に検証、未実行の `<name>` への接触は実行時エラー、同名別パスは Fail-Fast。`func` 内の短い名前は自動変数（呼び出し終了で解放）、親バウンダリーを含む明示名だけ結合して残る。ADR-015 5.6）、`muton-script.md` 1 章に取り込み構文を記載。
  - **ADR-003 改訂**（うぇね決定 2026-12-19）: `import` はファイル直下にだけ書ける（ブロック内は構文エラー）。対象は静的に決まり（動的サーチは禁止）、書いた位置はロードのタイミングだけを決める（ADR-004 2 のロードノードも書いた位置に置く）。`use ... as` はどこでも書ける。`import` より前の行での使用は実行前エラー。試験 3 件を追加。
  - 既知障害: #18 から `import "path"` を外して P2 に、取り込み構文の未実装を #27（P1）として登録（優先度はうぇね了承）。`tests/syntax/import_path_ok` は `import_path_rejected`（拒否を期待）に変更し、取り込み構文の試験 5 件を追加（122 件中 96 PASS / 26 FAIL）。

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

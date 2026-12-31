#!/usr/bin/env bash
# muton スクリプトテストランナー
#
# 使い方（リポジトリ直下で実行。std/ の検索パスが相対のため）:
#   tests/run.sh [-n 回数] [-b muton_cli のパス] [カテゴリ or .mtn ...]
#
# 各 tests/<カテゴリ>/<名前>.mtn を N 回実行し、毎回次を検査する:
#   <名前>.out     … 標準出力の完全一致（ファイルがあれば）
#   <名前>.exit    … 終了コード（なければ .stderr が無いテストは 0 を期待）
#   <名前>.stderr  … 1 行ごとに部分一致。行頭 ! は「含まないこと」
#   <名前>.limit   … 実行時間の上限（秒）。超えたら FAIL
#   <名前>.in      … 標準入力に流す内容（なければ空）
#   <名前>.server  … 同じフォルダーにある Python サーバーの名前。毎回起動し、待ち受けポートを標準入力に流す
# tests/syntax/ 配下は `muton_cli parse` で構文解析のみ行い、.exit と .stderr だけを検査する。
# N 回のうち 1 回でも不一致なら FAIL（非決定性の検出のため）。
# fixtures/（取り込み用）と compare/（他言語比較、tests/compare/run.sh で実行）は対象外。
set -u
N=3
BIN=./target/release/muton_cli
TIMEOUT=${MUTON_TEST_TIMEOUT:-60}
while getopts "n:b:" o; do
  case $o in n) N=$OPTARG;; b) BIN=$OPTARG;; *) exit 2;; esac
done
shift $((OPTIND-1))
[ -x "$BIN" ] || { echo "muton_cli が見つかりません: $BIN（cargo build --release -p muton-cli）" >&2; exit 2; }

targets=("$@"); [ ${#targets[@]} -eq 0 ] && targets=(tests)
files=()
for t in "${targets[@]}"; do
  if [ -d "$t" ]; then while IFS= read -r f; do files+=("$f"); done < <(find "$t" -name '*.mtn' -not -path '*/fixtures/*' -not -path '*/compare/*' | sort)
  elif [ -d "tests/$t" ]; then while IFS= read -r f; do files+=("$f"); done < <(find "tests/$t" -name '*.mtn' -not -path '*/fixtures/*' -not -path '*/compare/*' | sort)
  else files+=("$t"); fi
done

pass=0; fail=0; tmp=$(mktemp -d); srv=""; trap '[ -n "$srv" ] && kill "$srv" 2>/dev/null; rm -rf "$tmp"' EXIT
for f in "${files[@]}"; do
  base=${f%.mtn}; ok=1; seen=()
  exp_exit=0; [ -f "$base.stderr" ] && exp_exit=""
  [ -f "$base.exit" ] && exp_exit=$(tr -d '[:space:]' < "$base.exit")
  limit=""; [ -f "$base.limit" ] && limit=$(tr -d '[:space:]' < "$base.limit")
  maxt=0
  input=/dev/null; [ -f "$base.in" ] && input="$base.in"
  cmd=(run --no-state); case "$f" in */syntax/*) cmd=(parse);; esac
  for ((i=1;i<=N;i++)); do
    rm -f target/muton-tests-*
    if [ -f "$base.server" ]; then
      : >"$tmp/port"; input="$tmp/port"
      python3 -I "$(dirname "$f")/$(tr -d '[:space:]' < "$base.server")" >"$tmp/port" 2>"$tmp/srverr" & srv=$!
      for ((w=0;w<100;w++)); do [ -s "$tmp/port" ] && break; sleep 0.05; done
    fi
    t0=$(date +%s.%N)
    timeout "$TIMEOUT" "$BIN" "${cmd[@]}" "$f" <"$input" >"$tmp/out" 2>"$tmp/err"; rc=$?
    if [ -n "$srv" ]; then kill "$srv"; wait "$srv"; srv=""; fi
    el=$(echo "$(date +%s.%N) - $t0" | bc)
    [ "$(echo "$el > $maxt" | bc)" = 1 ] && maxt=$el
    r=""
    [ -f "$base.out" ] && ! cmp -s "$tmp/out" "$base.out" && r="stdout=$(head -c 60 "$tmp/out" | tr '\n' '|')"
    [ -n "$exp_exit" ] && [ "$rc" != "$exp_exit" ] && r="$r exit=$rc"
    if [ -f "$base.stderr" ]; then
      while IFS= read -r pat; do
        [ -z "$pat" ] && continue
        if [ "${pat:0:1}" = "!" ]; then grep -qF -- "${pat:1}" "$tmp/err" && r="$r stderr含む'${pat:1}'"
        else grep -qF -- "$pat" "$tmp/err" || r="$r stderr欠落'$pat'"; fi
      done < "$base.stderr"
    fi
    [ -f "$base.server" ] && [ ! -s "$tmp/port" ] && r="$r サーバーが起動しません: $(head -c 200 "$tmp/srverr" | tr '\n' ' ')"
    [ -n "$limit" ] && [ "$(echo "$el > $limit" | bc)" = 1 ] && r="$r time=${el}s>${limit}s"
    if [ -n "$r" ]; then ok=0; seen+=("#$i:$r $(head -c 80 "$tmp/err" | tr '\n' ' ')"); fi
  done 2>/dev/null  # abort 時の bash ジョブ通知を抑止
  if [ $ok = 1 ]; then pass=$((pass+1)); printf "PASS %s (max %.2fs)\n" "$f" "$maxt"
  else fail=$((fail+1)); printf "FAIL %s (max %.2fs)\n" "$f" "$maxt"; for s in "${seen[@]}"; do echo "     $s"; done; fi
done
echo "---- $pass passed, $fail failed (各 $N 回実行)"
[ $fail = 0 ]

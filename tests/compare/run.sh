#!/usr/bin/env bash
# まとんと Python・Perl の実行時間を同じ処理で比べ、倍率を目標と照合する。
#
# 使い方（リポジトリ直下で実行）:
#   tests/compare/run.sh [-n 回数] [-b muton_cli のパス] [-t 目標倍率] [名前 ...]
#
#   -n  各処理系を N 回実行し、最良値（最短時間）を使う（既定 3）
#   -t  目標倍率（既定 20）。まとんの時間 ÷ 相手の時間がこれ以下なら OK
#   名前 tests/compare/<名前>.mtn を指定（省略時は全件）
#
# 判定:
#   3 つの処理系の標準出力が一致しない     … 終了コード 2（比較が成り立たない）
#   目標倍率を超えた処理がある             … 終了コード 1
#   すべて目標以内                         … 終了コード 0
# startup（起動のみ）は時間が短くぶれが大きいので、表に出すだけで判定しない。
# python3 / perl が無い場合は、その列を「-」にして判定から外す。
# 環境変数 GITHUB_STEP_SUMMARY があれば Markdown の表を追記する。
set -u
N=3
BIN=./target/release/muton_cli
TARGET=20
DIR=tests/compare
while getopts "n:b:t:" o; do
  case $o in n) N=$OPTARG;; b) BIN=$OPTARG;; t) TARGET=$OPTARG;; *) exit 2;; esac
done
shift $((OPTIND-1))
[ -x "$BIN" ] || { echo "muton_cli が見つかりません: $BIN（cargo build --release -p muton-cli）" >&2; exit 2; }

names=("$@")
if [ ${#names[@]} -eq 0 ]; then
  while IFS= read -r f; do names+=("$(basename "${f%.mtn}")"); done < <(find "$DIR" -maxdepth 1 -name '*.mtn' | sort)
fi

PY=$(command -v python3 || true)
PL=$(command -v perl || true)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT

# best <出力ファイル> <コマンド...>: N 回実行して最短の秒数を出力する。失敗したら空
best() {
  local out=$1; shift
  local b="" t0 el i
  for ((i=1;i<=N;i++)); do
    t0=$(date +%s.%N)
    "$@" </dev/null >"$out" 2>"$tmp/err" || { echo ""; return; }
    el=$(echo "$(date +%s.%N) - $t0" | bc)
    if [ -z "$b" ] || [ "$(echo "$el < $b" | bc)" = 1 ]; then b=$el; fi
  done
  echo "$b"
}

ratio() { # まとん秒 相手秒
  [ -z "$1" ] || [ -z "$2" ] && { echo "-"; return; }
  printf "%.1f" "$(echo "scale=3; $1 / $2" | bc)"
}

ver_py=$([ -n "$PY" ] && "$PY" -c 'import platform;print(platform.python_version())' || echo "なし")
ver_pl=$([ -n "$PL" ] && "$PL" -e 'printf "%vd", $^V' || echo "なし")
header="| 処理 | まとん | Python ${ver_py} | Perl ${ver_pl} | ÷Python | ÷Perl | 目標 ${TARGET} 倍以内 |"
rows=()
over=0; mismatch=0
for name in "${names[@]}"; do
  base=$DIR/$name
  tm=$(best "$tmp/m.out" "$BIN" run --no-state "$base.mtn")
  tp=""; tl=""
  [ -n "$PY" ] && [ -f "$base.py" ] && tp=$(best "$tmp/p.out" "$PY" -I "$base.py")
  [ -n "$PL" ] && [ -f "$base.pl" ] && tl=$(best "$tmp/l.out" "$PL" "$base.pl")
  note=""
  if [ -z "$tm" ]; then note="まとんの実行に失敗"; mismatch=1; fi
  [ -n "$tp" ] && ! cmp -s "$tmp/m.out" "$tmp/p.out" && { note="出力が Python と不一致"; mismatch=1; }
  [ -n "$tl" ] && ! cmp -s "$tmp/m.out" "$tmp/l.out" && { note="出力が Perl と不一致"; mismatch=1; }
  rp=$(ratio "$tm" "$tp"); rl=$(ratio "$tm" "$tl")
  judge="OK"
  if [ "$name" = startup ]; then judge="（判定しない）"
  elif [ -n "$note" ]; then judge="NG（$note）"
  else
    for r in "$rp" "$rl"; do
      [ "$r" = "-" ] && continue
      [ "$(echo "$r > $TARGET" | bc)" = 1 ] && judge="NG"
    done
    [ "$judge" = NG ] && over=1
  fi
  fmt() { [ -z "$1" ] && echo "-" || printf "%.3f 秒" "$1"; }
  rows+=("| $name | $(fmt "$tm") | $(fmt "$tp") | $(fmt "$tl") | $rp | $rl | $judge |")
done

table=$(printf '%s\n' "$header" "| :-- | --: | --: | --: | --: | --: | :-- |" "${rows[@]}")
echo "$table"
echo
echo "（各 $N 回の最良値。倍率＝まとんの時間 ÷ 相手の時間）"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  { echo "## Python・Perl との性能比較"; echo; echo "$table"; echo; echo "各 $N 回の最良値。倍率＝まとんの時間 ÷ 相手の時間。"; } >> "$GITHUB_STEP_SUMMARY"
fi
[ $mismatch = 1 ] && exit 2
[ $over = 1 ] && exit 1
exit 0

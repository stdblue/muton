#!/usr/bin/env bash
# LLM 向け資料の検証
#   - docs/llm/good-vs-bad.md の ```muton ブロックを取り出して実行する
#       // ✅ GOOD … 終了コード 0 であること
#       // ❌ BAD  … 構文エラーか実行時エラーで止まること（「エラーにならず」と書いた例は除く）
#       // ⚠️ AVOID … 実行するだけ（結果は検査しない）
#   - examples/llm/ のサンプルを tests/run.sh で検証する（pending/ は除く）
# 使い方（リポジトリ直下で）: scripts/check-llm-docs.sh [-b muton_cli のパス]
set -u
BIN=./target/release/muton_cli
while getopts "b:" o; do case $o in b) BIN=$OPTARG;; *) exit 2;; esac; done
[ -x "$BIN" ] || { echo "muton_cli が見つかりません: $BIN（cargo build --release -p muton-cli）" >&2; exit 2; }
mkdir -p target
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
awk -v dir="$tmp" '
  /^```muton[[:space:]]*$/ { n++; f = sprintf("%s/%03d.mtn", dir, n); inb = 1; next }
  /^```[[:space:]]*$/ && inb { inb = 0; close(f); next }
  inb { print > f }
' docs/llm/good-vs-bad.md
pass=0; fail=0
for f in "$tmp"/*.mtn; do
  head1=$(head -1 "$f")
  "$BIN" run --no-state "$f" </dev/null >"$tmp/out" 2>"$tmp/err"; rc=$?
  case "$head1" in
    *"✅ GOOD"*) [ $rc -eq 0 ] && ok=1 || ok=0 ;;
    *"❌ BAD"*) if [[ "$head1" == *"エラーにならず"* ]]; then ok=1; else [ $rc -ne 0 ] && ok=1 || ok=0; fi ;;
    *) ok=1 ;;
  esac
  if [ $ok -eq 1 ]; then pass=$((pass+1)); else
    fail=$((fail+1)); echo "FAIL good-vs-bad block $(basename "$f") rc=$rc: $head1"; head -c 200 "$tmp/err"; echo
  fi
done
rm -f target/muton-llm-*
echo "---- good-vs-bad: $pass passed, $fail failed"
tests/run.sh -n "${MUTON_LLM_RUNS:-3}" -b "$BIN" $(ls examples/llm/*.mtn) || fail=$((fail+1))
[ $fail -eq 0 ]

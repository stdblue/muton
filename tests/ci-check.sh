#!/usr/bin/env bash
# tests/run.sh の結果を既知の FAIL 一覧（tests/expected-failures.txt）と照合する。
#
# 使い方（リポジトリ直下で実行）:
#   tests/ci-check.sh [-n 回数] [-b muton_cli のパス] [-e 一覧ファイル] [カテゴリ or .mtn ...]
#
# 判定:
#   新しい FAIL（一覧に無いテストが FAIL）      … 終了コード 1
#   既知 FAIL の解消（一覧にあるテストが PASS）  … 終了コード 1（一覧から行を消す）
#   一覧に存在しないファイルがある              … 終了コード 1
#   上記なし                                    … 終了コード 0
# 環境変数 GITHUB_STEP_SUMMARY があれば Markdown の要約を追記する。
set -u
N=3
BIN=./target/release/muton_cli
EXPECTED=tests/expected-failures.txt
while getopts "n:b:e:" o; do
  case $o in n) N=$OPTARG;; b) BIN=$OPTARG;; e) EXPECTED=$OPTARG;; *) exit 2;; esac
done
shift $((OPTIND-1))
[ -f "$EXPECTED" ] || { echo "一覧が見つかりません: $EXPECTED" >&2; exit 2; }

log=$(mktemp); trap 'rm -f "$log"' EXIT
tests/run.sh -n "$N" -b "$BIN" "$@" | tee "$log"
rc=${PIPESTATUS[0]}
# run.sh は 0（全 PASS）か 1（FAIL あり）を返す。それ以外は実行自体の失敗
if [ "$rc" != 0 ] && [ "$rc" != 1 ]; then echo "tests/run.sh が異常終了しました（終了コード $rc）" >&2; exit "$rc"; fi

declare -A expected=() note=() result=()
while IFS= read -r line; do
  line=${line%%$'\r'}
  path=$(printf '%s' "${line%%#*}" | tr -d '[:space:]')
  [ -z "$path" ] && continue
  expected[$path]=1
  case $line in *'#'*) note[$path]=$(printf '%s' "${line#*#}" | sed 's/^ *//');; esac
done < "$EXPECTED"

while read -r status path _; do
  case $status in PASS|FAIL) result[$path]=$status;; esac
done < "$log"

new_fail=(); fixed=(); missing=(); known=0
for p in $(printf '%s\n' "${!result[@]}" | sort); do
  if [ "${result[$p]}" = FAIL ]; then
    if [ -n "${expected[$p]:-}" ]; then known=$((known+1)); else new_fail+=("$p"); fi
  elif [ -n "${expected[$p]:-}" ]; then fixed+=("$p"); fi
done
for p in $(printf '%s\n' "${!expected[@]}" | sort); do
  [ -f "$p" ] || missing+=("$p")
done

total=${#result[@]}
echo
echo "==== 既知 FAIL 一覧との照合（$EXPECTED）"
echo "実行 $total 件 / 既知 FAIL $known 件 / 新しい FAIL ${#new_fail[@]} 件 / 解消 ${#fixed[@]} 件"
for p in "${new_fail[@]}"; do echo "::error file=$p::新しい FAIL: $p"; done
for p in "${fixed[@]}"; do echo "::error file=$p::既知 FAIL が PASS になりました（#${note[$p]:-?}）。$EXPECTED から行を消し、KNOWN_ISSUES.md を更新してください: $p"; done
for p in "${missing[@]}"; do echo "::error file=$EXPECTED::一覧にあるファイルが存在しません: $p"; done

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "### ゴールデンテスト: $* （各 $N 回）"
    echo
    echo "| 実行 | 既知 FAIL | 新しい FAIL | 解消 |"
    echo "| --: | --: | --: | --: |"
    echo "| $total | $known | ${#new_fail[@]} | ${#fixed[@]} |"
    echo
    if [ ${#new_fail[@]} -gt 0 ]; then
      echo "**新しい FAIL**"; echo
      for p in "${new_fail[@]}"; do
        echo "- \`$p\`"
        # run.sh の詳細行（FAIL 行の直後の字下げ行）を添える
        awk -v p="$p" '$1=="FAIL" && $2==p {f=1; next} f && /^     / {print "  - " substr($0,6); next} {f=0}' "$log" | head -5 | sed 's/`/'"'"'/g'
      done
      echo
    fi
    if [ ${#fixed[@]} -gt 0 ]; then
      echo "**既知 FAIL の解消**（\`$EXPECTED\` から消してください）"; echo
      for p in "${fixed[@]}"; do echo "- \`$p\`（#${note[$p]:-?}）"; done
      echo
    fi
    if [ ${#missing[@]} -gt 0 ]; then
      echo "**一覧にあるが存在しないファイル**"; echo
      for p in "${missing[@]}"; do echo "- \`$p\`"; done
      echo
    fi
  } >> "$GITHUB_STEP_SUMMARY"
fi

[ ${#new_fail[@]} -eq 0 ] && [ ${#fixed[@]} -eq 0 ] && [ ${#missing[@]} -eq 0 ]

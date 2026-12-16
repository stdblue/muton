"""ブロック数に対する実行時間のスケールを測るスクリプトを生成する。

使い方: python3 tests/perf/gen_scale.py 200 2000
  -> target/perf/scale200.mtn, target/perf/scale2000.mtn を生成
2 万要素の配列を持つ状態で `{ c += 1; }` を N ブロック並べる。
v0.1.3 実測（Linux 4 コア）: 200 ブロック 0.6 秒、2,000 ブロック 31.8 秒。
"""
import os, sys
os.makedirs("target/perf", exist_ok=True)
for n in map(int, sys.argv[1:] or ["200", "2000"]):
    path = f"target/perf/scale{n}.mtn"
    with open(path, "w") as f:
        f.write("var big = [" + ",".join(str(i) for i in range(20000)) + "];\nvar c = 0;\n")
        f.write("{ c += 1; }\n" * n)
        f.write("stdout << c << endl;\n")
    print(path)

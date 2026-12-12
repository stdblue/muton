# Windows (MSVC) 向け LLVM 18 + `inkwell` セットアップガイド

`mutonse` の LLVM JIT バックエンド（`--features llvm-jit`）を Windows (`x86_64-pc-windows-msvc`) でビルド・実行するための手順です。

> [!IMPORTANT]
> 通常の `winget install LLVM.LLVM` 公式インストーラには `llvm-config.exe` および開発用静的ライブラリ（`LLVMCore.lib` 等）が含まれないため、`inkwell` / `llvm-sys` のリンクには開発用バイナリが必要です。

---

## 方法 A: 事前ビルド済み LLVM 18 MSVC 開発バイナリを使う（最速・推奨）

1. MSVC 17 (Visual Studio 2022) 向けにビルドされた LLVM 18.1 開発アーカイブ（例: `llvm-18.1.8-windows-amd64-msvc17-msvcrt.7z`）を取得し、任意のディレクトリ（例: `C:\llvm-18`）に展開する。
   - `C:\llvm-18\bin\llvm-config.exe` と `C:\llvm-18\lib\LLVMCore.lib` が存在することを確認する。
2. PowerShell で環境変数を設定する：
   ```powershell
   $env:LLVM_SYS_180_PREFIX = "C:\llvm-18"
   # 永続化する場合:
   [Environment]::SetEnvironmentVariable("LLVM_SYS_180_PREFIX", "C:\llvm-18", "User")
   ```
3. `llvm-jit` 機能を有効にしてテスト・実行する：
   ```powershell
   cargo test --features llvm-jit
   cargo run --features llvm-jit -p muton-cli -- run --jit examples/hello.muton
   ```

---

## 方法 B: `vcpkg` で導入する

```powershell
vcpkg install llvm:x64-windows-static-md
$env:LLVM_SYS_180_PREFIX = "<vcpkg_root>\installed\x64-windows-static-md"
cargo test --features llvm-jit
```

---

## 備考（ハイブリッド実行）

- `--features llvm-jit` が無効な通常ビルドでも、`ExecutionMode::Interpreter` により全機能が動作します。
- `--features llvm-jit` が有効な場合、整数演算・ループ等のブロックは LLVM JIT でネイティブコード実行され、文字列・ストリーム等の動的処理は自動的にインタープリタへフォールバックします。

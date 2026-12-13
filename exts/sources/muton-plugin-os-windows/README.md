# muton-plugin-os-windows

`mutonse` 向けの **Windows OS 操作用 gRPC プラグイン** です。  
デフォルトで Windows Named Pipe（`pipe://muton_plugin_os_windows`）経由の gRPC（`mutonse.v1.MutonPlugin`）で接続し、Win32 API（`windows-sys`）を使ってネイティブに OS 操作・レジストリ・Windows サービス・COM オートメーション・WMI クエリを実行します。

詳細な引数・型マッピング・実用レシピについては **[API_MANUAL.md](./API_MANUAL.md)** を参照してください。

---

## 1. ビルド・起動方法

### ビルド

```powershell
cargo build -p muton-plugin-os-windows --release
```

### 起動

```powershell
cargo run -p muton-plugin-os-windows
```

起動すると、`mutonse` のローカル Service Mesh に以下のデフォルト設定で自動登録されます。

- **サービス名（名前空間）**: `ext.os.windows`
- **エンドポイント**: `pipe://muton_plugin_os_windows`（実体: `\\.\pipe\muton_plugin_os_windows`）

`Ctrl+C` で終了すると、Service Mesh からの登録解除が自動的に行われます。

### CLI オプション

| オプション | デフォルト値 | 説明 |
| :--- | :--- | :--- |
| `--listen <ENDPOINT>` | `pipe://muton_plugin_os_windows` | 待受エンドポイント（`pipe://...`、`\\.\pipe\...`、または TCP `host:port`） |
| `--service <NAME>` | `ext.os.windows` | Service Mesh に登録するサービス名 |
| `-h`, `--help` | — | ヘルプを表示 |

例：パイプ名やサービス名を変更して起動する場合

```powershell
cargo run -p muton-plugin-os-windows -- --listen pipe://my_win_plugin --service ext.os.windows
```

例：TCP（HTTP/2 gRPC）で待受する場合

```powershell
cargo run -p muton-plugin-os-windows -- --listen 127.0.0.1:50053
```

---

## 2. muton スクリプト / REPL からの使い方

プラグインが起動している状態で、`muton` スクリプトや REPL から `import ext.os.windows;` を実行すると自動的にパイプエンドポイントが解決・マウントされます。

```muton
import ext.os.windows;

// システム情報を取得して表示
ext.os.windows:sysinfo() >> stdout;

// 実行中プロセスをフィルタして表示
ext.os.windows:processes("muton") >> stdout;

// Windows サービスの状態を確認
ext.os.windows:service_status("RpcSs") >> stdout;
```

---

## 3. 提供セレクタ一覧

### システム情報・プロセス操作

| セレクタ | 引数 | 戻り値 | 説明 |
| :--- | :--- | :--- | :--- |
| `:sysinfo()` | なし | `String`（JSON） | ホスト名、OSバージョン、アーキテクチャ、CPU数、総/空きメモリ（MB）、メモリ使用率、稼働時間（ms）を返します |
| `:processes([filter])` | `filter?: String` | `Array<String>`（JSON配列） | 実行中プロセス一覧（`pid`, `ppid`, `threads`, `name`）を返します。`filter` 指定時は大文字小文字無視で部分一致フィルタします |
| `:kill(pid)` | `pid: Int` | `Bool` | 指定 PID のプロセスを強制終了します（`OpenProcess` + `TerminateProcess`） |
| `:exec(program, [args...])` | `program: String`, `args?: Array \| String...` | `String` | 外部コマンドを実行し標準出力を返します。終了コードが 0 以外の場合はエラーになります |
| `:powershell(script)` | `script: String` | `String` | `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command` でスクリプトを実行し標準出力を返します |
| `:open(target, [params])` | `target: String`, `params?: String` | `Bool` | `ShellExecuteW` でファイル・フォルダ・URL・アプリを Windows の関連付けで開きます |

#### 使用例

```muton
import ext.os.windows;

ext.os.windows:sysinfo() >> stdout;
ext.os.windows:processes("powershell") >> stdout;
ext.os.windows:exec("cmd.exe", "/C", "echo", "hello") >> stdout;
ext.os.windows:powershell("Get-Date -Format o") >> stdout;
ext.os.windows:open("https://example.com");
```

### レジストリ操作

ルートキーは `HKCU`（`HKEY_CURRENT_USER`）、`HKLM`（`HKEY_LOCAL_MACHINE`）、`HKCR`（`HKEY_CLASSES_ROOT`）、`HKU`（`HKEY_USERS`）、`HKCC`（`HKEY_CURRENT_CONFIG`）に対応しています。

| セレクタ | 引数 | 戻り値 | 説明 |
| :--- | :--- | :--- | :--- |
| `:reg_get(key_path, value_name)` | `key_path: String`, `value_name: String` | `String \| Int \| Array<String>` | レジストリ値を取得します（`REG_SZ` / `REG_EXPAND_SZ` / `REG_DWORD` / `REG_QWORD` / `REG_MULTI_SZ` 対応） |
| `:reg_set(key_path, value_name, value)` | `key_path: String`, `value_name: String`, `value: String \| Int \| Bool \| Array` | `Bool` | レジストリ値を書き込みます（キーが存在しない場合は自動作成） |
| `:reg_delete(key_path, value_name)` | `key_path: String`, `value_name: String` | `Bool` | 指定したレジストリ値を削除します |

#### 使用例

```muton
import ext.os.windows;

// 読み取り
ext.os.windows:reg_get("HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", "ProductName") >> stdout;

// 書き込み・読み取り・削除
ext.os.windows:reg_set("HKCU\\Software\\MyMutonApp", "Greeting", "Hello");
ext.os.windows:reg_set("HKCU\\Software\\MyMutonApp", "Count", 42);
ext.os.windows:reg_get("HKCU\\Software\\MyMutonApp", "Greeting") >> stdout;
ext.os.windows:reg_delete("HKCU\\Software\\MyMutonApp", "Greeting");
```

### Windows サービス操作

| セレクタ | 引数 | 戻り値 | 説明 |
| :--- | :--- | :--- | :--- |
| `:services([filter])` | `filter?: String` | `Array<String>`（JSON配列） | Windows サービス一覧（`name`, `display_name`, `state`, `pid`）を返します。`filter` で名前・表示名の部分一致フィルタが可能です |
| `:service_status(name)` | `name: String` | `String` | サービスの状態を返します（`running`, `stopped`, `start_pending`, `stop_pending`, `paused`, `continue_pending`, `pause_pending`, `unknown`） |
| `:service_start(name)` | `name: String` | `Bool` | 指定したサービスを開始します |
| `:service_stop(name)` | `name: String` | `Bool` | 指定したサービスを停止します |

#### 使用例

```muton
import ext.os.windows;

ext.os.windows:services("WinRM") >> stdout;
ext.os.windows:service_status("RpcSs") >> stdout;
```

### 汎用 COM オートメーション

専用 STA ワーカースレッド上で COM オブジェクトを管理し、ハンドル文字列（`"com:<id>"`）で操作します。

| セレクタ | 引数 | 戻り値 | 説明 |
| :--- | :--- | :--- | :--- |
| `:com_create(prog_id)` | `prog_id: String` | `String`（`"com:<id>"`） | ProgID から COM オブジェクトを生成してハンドルを返します |
| `:com_get(handle, prop)` | `handle`, `prop: String` | `Value` | プロパティ値を取得します（COM オブジェクト返却時は自動で新ハンドル化） |
| `:com_set(handle, prop, val)` | `handle`, `prop: String`, `val: Value` | `Bool` | プロパティ値を設定します |
| `:com_call(handle, method, [args...])` | `handle`, `method: String`, `args...` | `Value` | メソッドを呼び出します |
| `:com_release(handle)` | `handle` | `Bool` | COM ハンドルを解放します |
| `:com_list()` | なし | `Array<String>`（JSON配列） | 生存中の COM ハンドル一覧を返します |

#### 使用例

```muton
import ext.os.windows;

var sh = ext.os.windows:com_create("WScript.Shell");
ext.os.windows:com_call(sh, "ExpandEnvironmentStrings", "%TEMP%") >> stdout;
ext.os.windows:com_release(sh);
```

### WMI（Windows Management Instrumentation）

| セレクタ | 引数 | 戻り値 | 説明 |
| :--- | :--- | :--- | :--- |
| `:wmi_query(wql, [namespace])` | `wql: String`, `namespace?: String` | `Array<String>`（JSON配列） | WQL クエリを実行し各 WMI オブジェクトを JSON 配列で返します（既定名前空間: `root\cimv2`） |

#### 使用例

```muton
import ext.os.windows;

ext.os.windows:wmi_query("SELECT Caption, Version FROM Win32_OperatingSystem") >> stdout;
```

### 補助

| セレクタ | 引数 | 戻り値 | 説明 |
| :--- | :--- | :--- | :--- |
| `:selectors()` | なし | `Array<String>` | サポートされている全セレクタ名の一覧を返します |

---

## 4. 権限・注意事項

- **`HKLM` への書き込み**、**サービスの開始・停止（`:service_start` / `:service_stop`）**、**管理者権限プロセスの終了（`:kill`）** などを行う場合は、`muton-plugin-os-windows` を管理者権限で起動してください。
- プラグインは `mutonse` 本体とは別プロセスで動作するため、プラグイン側でエラーが発生しても `mutonse` 本体は安全に動作を継続します。
- 非 Windows 環境でもワークスペースのビルドは通りますが、Win32 API を使用するセレクタを呼び出すと未対応エラーを返します。

---

## 5. テスト

```powershell
cargo test -p muton-plugin-os-windows
```

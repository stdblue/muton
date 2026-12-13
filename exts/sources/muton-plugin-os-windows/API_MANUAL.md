# muton-plugin-os-windows API マニュアル

本ドキュメントは、`muton` から Windows OS 機能・レジストリ・Windows サービス・COM オートメーション・WMI（Windows Management Instrumentation）を操作するための gRPC プラグイン **`muton-plugin-os-windows`** の包括的な API リファレンスです。

---

## 目次

1. [接続・プロトコル仕様](#1-接続プロトコル仕様)
2. [型マッピング仕様](#2-型マッピング仕様)
3. [システム情報・プロセス操作 API](#3-システム情報プロセス操作-api)
4. [レジストリ操作 API](#4-レジストリ操作-api)
5. [Windows サービス操作 API](#5-windows-サービス操作-api)
6. [汎用 COM オートメーション API](#6-汎用-com-オートメーション-api)
7. [WMI（Windows Management Instrumentation）API](#7-wmiwindows-management-instrumentationapi)
8. [補助 API](#8-補助-api)
9. [エラーハンドリング・権限・注意事項](#9-エラーハンドリング権限注意事項)

---

## 1. 接続・プロトコル仕様

- **プロトコル**: gRPC（`mutonse.v1.MutonPlugin/CallMessage`）
- **デフォルトトランスポート**: Windows Named Pipe（`pipe://muton_plugin_os_windows` → 実体 `\\.\pipe\muton_plugin_os_windows`）
- **デフォルトサービス名**: `ext.os.windows`
- **TCP 切替**: `--listen 127.0.0.1:50053` を指定すると HTTP/2 TCP で待受可能
- **呼び出し構文**:
  ```muton
  import ext.os.windows;
  ext.os.windows:<selector>(arg1, arg2, ...);
  ```

---

## 2. 型マッピング仕様

### レジストリ型 ⇔ `muton::Value`

| Windows レジストリ型 | 読み取り (`:reg_get`) | 書き込み (`:reg_set`) |
| :--- | :--- | :--- |
| `REG_SZ` / `REG_EXPAND_SZ` | `String` | `String` → `REG_SZ` |
| `REG_DWORD` | `Int` | `0 <= n <= u32::MAX` の `Int` / `Bool` → `REG_DWORD` |
| `REG_QWORD` | `Int` | `u32` 範囲外の `Int` → `REG_QWORD` |
| `REG_MULTI_SZ` | `Array<String>` | `Array` → `REG_MULTI_SZ` |
| その他バイナリ型 | `String`（`"reg_type(<code>):<hex>"`） | 未対応（エラー） |

### COM `VARIANT` ⇔ `muton::Value`

| COM `VARIANT` 型 | 戻り値変換 (`VARIANT` → `Value`) | 引数変換 (`Value` → `VARIANT`) |
| :--- | :--- | :--- |
| `VT_EMPTY` / `VT_NULL` | `Null` | `Null` → `VT_NULL` |
| `VT_BOOL` | `Bool` | `Bool` → `VT_BOOL` |
| `VT_I2` / `VT_I4` / `VT_I8` / `VT_UI*` | `Int` | `Int` → `VT_I4`（範囲外は `VT_I8`） |
| `VT_R4` / `VT_R8` | `Float` | `Float` → `VT_R8` |
| `VT_BSTR` | `String` | `String` → `VT_BSTR`（`"com:<id>"` 形式かつ登録済みハンドルなら `VT_DISPATCH`） |
| `VT_DISPATCH` / `VT_UNKNOWN`(QI可) | **自動でハンドル登録**し `String`（`"com:<id>"`）を返却 | 登録済み `"com:<id>"` → `VT_DISPATCH` |
| `VT_ARRAY`（1次元 `SAFEARRAY`） | `Array<Value>` | 未対応（エラー） |

---

## 3. システム情報・プロセス操作 API

### `:sysinfo()`
- **引数**: なし
- **戻り値**: `String`（JSON オブジェクト）
  ```json
  {
    "computer_name": "MY-PC",
    "os_version": "Windows 10 Pro 22H2 (Build 19045)",
    "arch": "x86_64",
    "cpu_count": 16,
    "total_memory_mb": 32768,
    "avail_memory_mb": 18420,
    "memory_load_pct": 43,
    "uptime_ms": 12345678
  }
  ```
- **使用例**:
  ```muton
  ext.os.windows:sysinfo() >> stdout;
  ```

### `:processes([filter])`
- **引数**:
  - `filter`（省略可 / `String | Null`）: プロセス名の部分一致フィルタ（大文字小文字区別なし）
- **戻り値**: `Array<String>`（各要素が JSON 文字列: `{"pid":1234,"ppid":567,"threads":12,"name":"notepad.exe"}`）
- **使用例**:
  ```muton
  ext.os.windows:processes() >> stdout;
  ext.os.windows:processes("muton") >> stdout;
  ```

### `:kill(pid)`
- **引数**:
  - `pid`（必須 / 非負 `Int`）: 終了対象のプロセス ID
- **戻り値**: `Bool`（成功時 `true`）
- **使用例**:
  ```muton
  ext.os.windows:kill(12345);
  ```

### `:exec(program, [args...])`
- **引数**:
  - `program`（必須 / `String`）: 実行ファイル名またはパス
  - `args`（省略可）: 2 番目の引数として `Array` を渡すか、複数引数として並べて指定
- **戻り値**: `String`（標準出力）。終了コードが 0 以外のときはエラー（標準エラー出力を含む）
- **使用例**:
  ```muton
  ext.os.windows:exec("cmd.exe", "/C", "echo", "hello") >> stdout;
  ```

### `:powershell(script)`
- **引数**:
  - `script`（必須 / `String`）: PowerShell コマンド／スクリプト文字列
- **戻り値**: `String`（標準出力）
- **実行フラグ**: `-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command`
- **使用例**:
  ```muton
  ext.os.windows:powershell("Get-Date -Format o") >> stdout;
  ```

### `:open(target, [params])`
- **引数**:
  - `target`（必須 / `String`）: 開くファイル・フォルダ・URL・実行ファイル
  - `params`（省略可 / `String | Null`）: 起動パラメータ
- **戻り値**: `Bool`（成功時 `true`）
- **使用例**:
  ```muton
  ext.os.windows:open("https://example.com");
  ext.os.windows:open("notepad.exe", "README.md");
  ```

---

## 4. レジストリ操作 API

`key_path` の先頭には以下のいずれかのルートキーを指定します（区切り文字は `\` または `/` が利用可能）。
- `HKCU` / `HKEY_CURRENT_USER`
- `HKLM` / `HKEY_LOCAL_MACHINE`
- `HKCR` / `HKEY_CLASSES_ROOT`
- `HKU` / `HKEY_USERS`
- `HKCC` / `HKEY_CURRENT_CONFIG`

### `:reg_get(key_path, value_name)`
- **引数**:
  - `key_path`（必須 / `String`）: レジストリキーパス
  - `value_name`（必須 / `String`）: 値の名前（既定値は `""`）
- **戻り値**: `String | Int | Array<String>`
- **使用例**:
  ```muton
  ext.os.windows:reg_get("HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", "ProductName") >> stdout;
  ```

### `:reg_set(key_path, value_name, value)`
- **引数**:
  - `key_path`（必須 / `String`）: レジストリキーパス（未作成なら自動作成）
  - `value_name`（必須 / `String`）: 値の名前
  - `value`（必須 / `String | Int | Bool | Array`）: 書き込む値
- **戻り値**: `Bool`（成功時 `true`）
- **使用例**:
  ```muton
  ext.os.windows:reg_set("HKCU\\Software\\MyMutonApp", "Mode", "prod");
  ext.os.windows:reg_set("HKCU\\Software\\MyMutonApp", "RetryCount", 3);
  ```

### `:reg_delete(key_path, value_name)`
- **引数**:
  - `key_path`（必須 / `String`）: レジストリキーパス
  - `value_name`（必須 / `String`）: 削除する値の名前
- **戻り値**: `Bool`（成功時 `true`）
- **使用例**:
  ```muton
  ext.os.windows:reg_delete("HKCU\\Software\\MyMutonApp", "Mode");
  ```

---

## 5. Windows サービス操作 API

### `:services([filter])`
- **引数**:
  - `filter`（省略可 / `String | Null`）: サービス名または表示名の部分一致フィルタ（大文字小文字区別なし）
- **戻り値**: `Array<String>`（各要素が JSON 文字列: `{"name":"RpcSs","display_name":"Remote Procedure Call (RPC)","state":"running","pid":824}`）
- **使用例**:
  ```muton
  ext.os.windows:services("EventLog") >> stdout;
  ```

### `:service_status(name)`
- **引数**:
  - `name`（必須 / `String`）: サービス名（例: `"RpcSs"`, `"Spooler"`）
- **戻り値**: `String`（`"running"`, `"stopped"`, `"start_pending"`, `"stop_pending"`, `"paused"`, `"continue_pending"`, `"pause_pending"`, `"unknown"`）
- **使用例**:
  ```muton
  ext.os.windows:service_status("RpcSs") >> stdout;
  ```

### `:service_start(name)` / `:service_stop(name)`
- **引数**:
  - `name`（必須 / `String`）: サービス名
- **戻り値**: `Bool`（成功時 `true`）
- **使用例**:
  ```muton
  ext.os.windows:service_start("Spooler");
  ext.os.windows:service_stop("Spooler");
  ```

---

## 6. 汎用 COM オートメーション API

COM オブジェクトはプラグイン内部の **専用 STA（Single-Threaded Apartment）ワーカースレッド** 上で管理され、スクリプト側にはハンドル文字列 **`"com:<id>"`**（例: `"com:1"`）として返されます。

- メソッドやプロパティの戻り値が別の COM オブジェクト（`IDispatch`）だった場合も、自動的に新しいハンドル（`"com:<id>"`）として登録されます。
- 不要になったハンドルは必ず `:com_release(handle)` で解放してください（未解放ハンドルは `:com_list()` で確認できます）。

### `:com_create(prog_id)`
- **引数**:
  - `prog_id`（必須 / `String`）: COM ProgID（例: `"WScript.Shell"`, `"Scripting.Dictionary"`, `"Scripting.FileSystemObject"`, `"Schedule.Service"`, `"Excel.Application"`）
- **戻り値**: `String`（COM ハンドル `"com:<id>"`）

### `:com_get(handle, property)`
- **引数**:
  - `handle`（必須 / `String` `"com:<id>"` または正の `Int`）: COM ハンドル
  - `property`（必須 / `String`）: プロパティ名
- **戻り値**: `Value`（`VARIANT` 変換結果。COM オブジェクトの場合は新しいハンドル `"com:<id>"`）

### `:com_set(handle, property, value)`
- **引数**:
  - `handle`（必須 / COM ハンドル）
  - `property`（必須 / `String`）: プロパティ名
  - `value`（必須 / `Value`）: 設定する値（別 COM ハンドル `"com:<id>"` も渡し可能）
- **戻り値**: `Bool`（成功時 `true`）

### `:com_call(handle, method, [args...])`
- **引数**:
  - `handle`（必須 / COM ハンドル）
  - `method`（必須 / `String`）: メソッド名（または引数付きプロパティ名）
  - `args...`（省略可 / `Value...`）: メソッド引数（複数指定可）
- **戻り値**: `Value`（`VARIANT` 変換結果。COM オブジェクトの場合は新しいハンドル `"com:<id>"`）

### `:com_release(handle)`
- **引数**:
  - `handle`（必須 / COM ハンドル）
- **戻り値**: `Bool`（解放成功時 `true`。未知のハンドルはエラー）

### `:com_list()`
- **引数**: なし
- **戻り値**: `Array<String>`（生存中の COM ハンドル一覧 JSON: `{"handle":"com:1","prog_id":"WScript.Shell"}`）

### COM 実用レシピ

#### 例 1: `WScript.Shell` で環境変数展開・カレントディレクトリ取得
```muton
import ext.os.windows;

var sh = ext.os.windows:com_create("WScript.Shell");
ext.os.windows:com_call(sh, "ExpandEnvironmentStrings", "%USERPROFILE%") >> stdout;
ext.os.windows:com_get(sh, "CurrentDirectory") >> stdout;
ext.os.windows:com_release(sh);
```

#### 例 2: `Scripting.Dictionary` のプロパティ設定とメソッド呼び出し
```muton
import ext.os.windows;

var d = ext.os.windows:com_create("Scripting.Dictionary");
ext.os.windows:com_set(d, "CompareMode", 1);
ext.os.windows:com_call(d, "Add", "host", "localhost");
ext.os.windows:com_call(d, "Item", "host") >> stdout;
ext.os.windows:com_get(d, "Count") >> stdout;
ext.os.windows:com_release(d);
```

#### 例 3: 子 COM オブジェクトの連鎖操作（`Schedule.Service` タスクスケジューラ）
```muton
import ext.os.windows;

var sched = ext.os.windows:com_create("Schedule.Service");
ext.os.windows:com_call(sched, "Connect");
var root = ext.os.windows:com_call(sched, "GetFolder", "\\");
ext.os.windows:com_get(root, "Path") >> stdout;
ext.os.windows:com_release(root);
ext.os.windows:com_release(sched);
```

---

## 7. WMI（Windows Management Instrumentation）API

内部で `WbemScripting.SWbemLocator` を COM STA スレッド経由で呼び出し、WQL クエリ結果をプロパティ名・値の JSON オブジェクト配列へ自動変換して返します。WMI 用の一時 COM オブジェクトはクエリ終了時に自動解放されます。

### `:wmi_query(wql, [namespace])`
- **引数**:
  - `wql`（必須 / `String`）: WMI クエリ（WQL）
  - `namespace`（省略可 / `String | Null`）: WMI 名前空間（デフォルト: `"root\\cimv2"`）
- **戻り値**: `Array<String>`（各要素が WMI オブジェクトの全プロパティを格納した JSON 文字列）

### WMI 実用レシピ

```muton
import ext.os.windows;

// OS 情報
ext.os.windows:wmi_query("SELECT Caption, Version, BuildNumber FROM Win32_OperatingSystem") >> stdout;

// 論理ディスクの空き容量
ext.os.windows:wmi_query("SELECT DeviceID, VolumeName, FreeSpace, Size FROM Win32_LogicalDisk WHERE DriveType = 3") >> stdout;

// CPU 情報
ext.os.windows:wmi_query("SELECT Name, NumberOfCores, NumberOfLogicalProcessors FROM Win32_Processor") >> stdout;

// 実行中サービス一覧（WMI 経由）
ext.os.windows:wmi_query("SELECT Name, DisplayName, ProcessId FROM Win32_Service WHERE State = 'Running'") >> stdout;
```

---

## 8. 補助 API

### `:selectors()`
- **引数**: なし
- **戻り値**: `Array<String>`（プラグインがサポートする全セレクタ名の一覧）

---

## 9. エラーハンドリング・権限・注意事項

### よくあるエラーと対処法

| エラー例 | 原因 | 対処 |
| :--- | :--- | :--- |
| `HRESULT 0x800401F3`（`CO_E_CLASSSTRING`） | 指定した ProgID がシステムに未登録 | ProgID の綴りや対象アプリ（例: Office 等）のインストールを確認 |
| `HRESULT 0x80020006`（`DISP_E_UNKNOWNNAME`） | メソッド名／プロパティ名が存在しない | COM オブジェクトの正確なメンバー名を確認 |
| `code 5` / `HRESULT 0x80070005`（アクセス拒否） | 管理者権限が必要な操作（`HKLM` 書き込み、`service_start`/`stop`、特権プロセス `kill` 等） | `muton-plugin-os-windows` を管理者権限で起動 |
| `unknown COM handle 'com:<id>'` | 既に `:com_release` 済み、または存在しないハンドル | `:com_list()` で生存中のハンドルを確認 |

### `muton` の `recover` パイプラインによる安全なエラー処理例

```muton
import ext.os.windows;

ext.os.windows:reg_get("HKCU\\Software\\NonExistent", "Key")
    >> recover("default_value")
    >> stdout;
```

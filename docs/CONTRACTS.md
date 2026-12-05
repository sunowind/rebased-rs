# Rebased-rs 接口契约 v1（Wave 0 冻结）

> **状态**：冻结（frozen）。所有 Wave 1–5 并行 worker 以本文为唯一接口基线；修改任何签名 / 事件名 / scope 规则必须回到主脑走契约变更评审。
> **架构基准**：`docs/PLAN.md`（v2）。**参考源码基准**：`/Users/jianxiao/Project/personal/vendor/vs-idea-gittool`（v0.5.0，Apache-2.0）。
> **JSON 命名约定**：跨边界 DTO 一律 camelCase（Rust 侧 `#[serde(rename_all = "camelCase")]` + ts-rs 同步）；未声明的字段一律视为禁止。

---

## 1. 总则

1. 前端与后端之间**只**通过本文定义的 RPC 命令与事件通道通信；禁止另开 `#[tauri::command]` 旁路。
2. 类型单一真源：`crates/rebased-types`（serde + ts-rs）→ `web/src/types/generated.ts`；任何前端手写类型必须能溯源到生成物。
3. 时间戳 / 整数：统一 `i64` + `#[ts(type = "number")]` 或 `f64`（ts-rs 默认把裸 `i64` 生成 `bigint`，禁止漂移为 `bigint`）。
4. 行号：行级编辑与 Diff/Merge 语义统一 **0-based 行号**；行内字符偏移在 WASM 出口转换为 **UTF-16 code units**。

---

## 2. RPC 传输契约

### 2.1 命令（前端 → 后端）

```ts
invoke('rpc', { scope: string, method: string, params?: unknown })
```

- `scope`：命名空间名或路由实例（见 §2.3）。
- `method`：命名空间内方法名（如 `openRepo`）。
- `params`：可选 JSON 对象，形状由 §4/§7 方法表冻结。

### 2.2 返回值

- **成功**：直接返回该方法的 JSON `result`（方法表声明出参）。
- **失败**：结构化错误，Tauri invoke promise reject 值为：

```json
{ "code": "string", "message": "string", "cancelled": false }
```

- `code`：稳定机器码（建议小写点分，如 `"git.failed"` / `"repo.notFound"` / `"dialog.dismissed"`）；`cancelled` 仅在取消类错误出现，其余情况省略（`#[serde(skip_serializing_if)]`）。
- `cancelled: true` 一切用户主动取消（Esc 关闭弹窗、取消进度）必须走此标志，不得用空结果冒充。

### 2.3 多命名空间路由规则

- 主窗口单连接可同时调用全部命名空间：`app.*`、`commit.*`、`branches.*`、`log.*`、`ops.*`。
- 实例路由 scope（冒号 + 实例 id）：
  - `log:<tabId>` —— Log 多 Tab（含 File History / Compare Refs Tab）。
  - `merge:<sessionId>` —— 三栏 Merge 窗口会话。
- 命名空间路由表（`src-tauri/src/rpc.rs`）：
  - `app` → 全局应用状态 / 仓库管理 / 设置。
  - `log` → 命名空间级方法（Tab 创建等）；实例方法走 `log:<tabId>`。
  - `commit` / `branches` / `ops` / `merge` 同理（Phase 内逐步启用，但 scope 语法自本文起冻结）。

### 2.4 事件（后端 → 前端）

```ts
listen('rpc:evt', (ev) => { scope: string, name: string, data: unknown })
```

- `scope`：`"app"`（广播给主窗口）或实例 scope（`"log:<tabId>"`、`"merge:<sessionId>"`，定向发到所属窗口）。
- 事件名见 §3。

---

## 3. 事件表（v1）

| scope | name | data | 说明 |
|---|---|---|---|
| `app` | `theme` | `{ themeClass: 'ij-dark' \| 'ij-light', dark: boolean }` | 深浅色主题切换（跟随系统） |
| `app` | `console` | `ConsoleLineEvent` | Git Console 新行（命令/输出/错误/结束） |
| `app` | `repos` | `RepoSummary[]` | 打开仓库列表变化（打开/关闭/状态刷新） |
| `app` | `toast` | `Toast` | 轻提示（auto dismiss） |
| `app` | `progress` | `Progress` | 后台操作进度（启动/更新/结束，`id` 关联） |
| `merge:<sessionId>` | `merge:closeRequested` | `{ sessionId: string }` | 关窗握手第 2 步：窗口欲关闭，前端应回 `flushAndClose` |

`ConsoleLineEvent`（v1）：

```json
{ "kind": "cmd" | "out" | "err" | "done", "text": "string", "repoRoot": "string|null", "exitCode": 0, "ts": 1700000000000 }
```

- `kind=done` 时 `exitCode` 必填；`ts` 为 Unix 毫秒（`i64` + `#[ts(type = "number")]`）。

`Toast` / `Progress` 形状由 P0-A 在 Wave 1 以 ts-rs 生成物冻结（`toast.*` / `progress.*` 字段在 generated.ts 中落地后回填本文附录 A；回填属契约附录扩充，不改变既有字段）。

---

## 4. Phase 0 必实现方法表（`app.*`，精确 JSON 入/出参）

所有方法 `params` 与 `result` 均为 camelCase JSON；`-> void` 表示返回 `null`（JSON `null`）。

| 方法 | 入参 | 出参 |
|---|---|---|
| `app.getState` | 无 | `{ repos: RepoSummary[], recentRepos: RecentRepo[], activeRepo: RepoSummary \| null, theme: { themeClass: 'ij-dark' \| 'ij-light', dark: boolean }, settings: AppSettings }` |
| `app.openRepo` | `{ path: string }` | `RepoSummary` |
| `app.closeRepo` | `{ root: string }` | `void` |
| `app.pickAndOpenRepo` | 无 | `RepoSummary \| null`（用户取消对话框 → `null`，**不是**错误） |
| `app.getConsoleHistory` | 无 | `ConsoleLineEvent[]`（按时间升序） |
| `app.clearConsole` | 无 | `void` |
| `app.getSettings` | 无 | `AppSettings` |
| `app.updateSettings` | `Partial<AppSettings>` | `AppSettings`（返回合并后的完整设置） |

核心 DTO（v1，ts-rs 生成物为准）：

```jsonc
// RepoSummary
{ "root": "string",          // realpath 规范化后的仓库根
  "name": "string",
  "activeBranch": "string | null",
  "headShort": "string | null",
  "ahead": 0, "behind": 0,
  "hasTrackedChanges": false }

// RecentRepo
{ "root": "string", "name": "string", "lastOpenedAt": 1700000000000 }

// AppSettings —— v1 仅冻结容器与已知键，其余键 Wave 1 由 P0-A/P0-C 联合冻结
{ "gitPath": "string | null",     // 手动覆盖 git 路径；null = 自动探测
  "themeMode": "auto",            // 'auto' | 'light' | 'dark'
  "consoleLineLimit": 1000 }
```

---

## 5. Rust crate 公开签名约定（供 P0-A/B/C 联编）

### 5.1 `rebased-types`

- 模块划分与类型名清单：`git.rs`（`Change`, `Ref`, `Remote`, `Stash`, `RepoInfo`, `Commit`, `CommitDetails`, `GraphRow`）、`log.rs`（`LogFilters`, `LogOptions`, `LogUiSettings`, `RowData`, `DetailsResult`, `FileDiffResult`）、`commit.rs`（`CommitViewState`, `ChangeListInfo`, `ShelfInfo`, `StashInfo`, `CommitOptions`）、`branches.rs`（`BranchesState`, `BranchesRepo`, `BranchRef`, `ActionItem`, `RefAddress`, branches tree payloads）、`merge.rs`（`MergeChange`, `ChangeState`, `MergeInit`, `MergeProgress`, `MergeFinish`, `MergeSettings`）、`ops.rs`（`PushPlan`, `RebaseTodoItem`, `WorktreeInfo`, `ConflictContext`, dialog payloads）、`rpc.rs`（`RpcRequest`, `RpcResponse`, 结构化错误, `AppEvent`）。
- 一切字段 camelCase；时间戳 `i64` + `#[ts(type = "number")]` 或 `f64`；避免 ts-rs 受限的复杂 `#[serde(tag)]` 嵌套。
- 导出闸门：`cargo test -p rebased-types` 时 `TS_RS_EXPORT_DIR=../../web/src/types` 导出，`scripts/gen-types.sh` 内执行 `git diff --exit-code web/src/types/generated.ts` 防漂移。

### 5.2 `rebased-core`（P0-B）

```rust
// error.rs
pub enum CoreError { Git(GitError), Cancelled(String), Io(...), Store(...), Invalid(...), ... }
// 必须实现 Serialize -> { code, message, cancelled? }（camelCase），与 §2.2 对齐
pub struct GitError { /* repo_root, args, exit_code, stderr, ... */ }

// env.rs
pub struct ShellEnv { pub path: OsString, pub ssh_auth_sock: Option<OsString>, pub gnupg_home: Option<OsString> }
impl ShellEnv {
    pub fn resolve(timeout: Duration) -> ShellEnv;        // $SHELL -ilc 'env -0'，2s 超时 + Homebrew 兜底
}

// exec.rs
impl GitExecutor {
    pub fn new(/* settings, shell env */) -> Self;
    pub async fn run(&self, repo_root: Option<&Path>, args: &[&str]) -> Result<GitOutput, CoreError>;
    pub fn subscribe_console(&self) -> broadcast::Receiver<ConsoleLineEvent>;
    pub fn console_history(&self) -> Vec<ConsoleLineEvent>;
}
// 注入全局参数：-c core.quotepath=false -c color.ui=false -c log.showSignature=false
// 环境变量：GIT_TERMINAL_PROMPT=0, LC_ALL=C, LANG=C

// store/mod.rs
impl Store {
    pub fn open(path: &Path) -> Result<Store, CoreError>;          // 建库 + 迁移到 schema v1
    pub fn list_open_repos(&self) -> Result<Vec<RecentRepo>, CoreError>;
    pub fn add_open_repo(&self, root: &str) -> Result<(), CoreError>;
    pub fn remove_open_repo(&self, root: &str) -> Result<(), CoreError>;
    pub fn list_recent_repos(&self) -> Result<Vec<RecentRepo>, CoreError>;
    pub fn get_kv(&self, key: &str) -> Result<Option<serde_json::Value>, CoreError>;
    pub fn set_kv(&self, key: &str, value: serde_json::Value) -> Result<(), CoreError>;
}
```

（以上为最低冻结面；P0-B 可在 crate 内部自由扩展实现细节，不得删改列出的公开项。）

### 5.3 `src-tauri`

- 唯一命令 `rpc`（已存在骨架），命名空间路由表注册式扩展：`rpc::register(scope_prefix, handler)`（P0-C 实现形状可调，但前端可见 wire 契约不变）。
- 窗口 label 冻结：`main` / `merge` / `diff`。

---

## 6. Merge 窗口关闭握手契约（Phase 4 冻结，Wave 5 实现）

1. `CloseRequested` → host 调 `api.prevent_close()`。
2. host 向该窗口 emit `merge:closeRequested { sessionId }`。
3. 前端读取 CodeMirror 文档与 `ChangeState[]`，invoke `rpc('merge:<sessionId>', 'flushAndClose', MergeFinish)`。
4. host 落盘进度（Save and Close 语义）后 `window.destroy()`。

`MergeFinish` 形状由 `rebased-types::merge`（P0-A）冻结。

---

## 7. Phase 1 预留方法表（Wave 2 实现，仅冻结方法名）

- `log.*`（命名空间级）：`openTab { mode: 'log' | 'fileHistory' | 'compareRefs', repoRoots, paths?, refs? } -> { tabId }`、`closeTab { tabId } -> void`、`setFilters { tabId, filters: LogFilters } -> void`、`setOptions { tabId, options: LogOptions } -> void`、`getUiSettings { tabId } -> LogUiSettings`、`setUiSettings { tabId, settings } -> void`、`loadMore { tabId, beforeGen? } -> void`、`refresh { tabId } -> void`、`getDetails { tabId, hash } -> DetailsResult`、`getFileDiff { tabId, ... } -> FileDiffResult`。
- `log:<tabId>`（实例级）：`rows { offset, limit } -> RowData[]`、`selectRow { hash } -> void`、`exportTo`（保留名）。
- `diff.*`：`open { repoRoot, before, after, path } -> { window }`（保留）、`getDiff`（同 `log.getFileDiff` 形状）。
- `blame.*`：`blameFile { repoRoot, path, revision? } -> BlameLine[]`、`blameRevision { repoRoot, hash, path } -> BlameLine[]`。
- 以上入参字段细节允许在 Wave 2 微调（表中未实现项不构成前端依赖），但**方法名与 scope 语法不得变更**。

---

## 8. 变更流程

- 本文件 v1 由 Wave 0 冻结。任何 worker 修改 §2–§5 即触发契约破坏，必须停止实现并向主脑申请契约修订（主脑评审通过后 bump v2 并广播）。
- 附录扩充（新增方法、新增事件、DTO 新增可选字段）由对应 Wave 的 worker 在交付说明中申报，主脑合入时统一回填。

---

## 附录 A：Wave 1 实装冻结回填

- **已冻结 DTO 精确命名**（以 `crates/rebased-types` & `web/src/types/generated.ts` 为单一真源）：
  - 事件信封类型：`RpcEvent`（对应 §5.1 中的事件信封）。
  - 提交选项类型：`CommitOptionsState`（对应 §5.1 中的提交选项）。
  - 通知与进度：`Toast { id, level: 'info' | 'warn' | 'error', title, message?, durationMs? }`、`ProgressEvent { id, title, message?, fraction?, done }`。
- **新增原生菜单事件**（`scope: "app"`，定向发往主窗口）：
  - `menu:openSettings`（`data: null`）—— macOS App 菜单 Settings (`⌘,`)。
  - `menu:toggleConsole`（`data: null`）—— macOS View 菜单 Toggle Git Console。
  - `menu:closeTab`（`data: null`）—— macOS File 菜单 Close Tab (`⌘W`)。

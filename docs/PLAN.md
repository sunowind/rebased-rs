# rebased-rs 详细架构与重构实施计划（v2 - 经 pi 实证评审修订）

> **参考源码基准**：`/Users/jianxiao/Project/personal/vendor/vs-idea-gittool`（v0.5.0，Apache-2.0）
> **目标形态**：macOS 优先的轻量级独立 Git 桌面客户端（对标 Rebased / IntelliJ Git 工作流）
> **核心技术选型**：Tauri 2 + Rust（Cargo Workspace）+ Vite / Preact 10 / CodeMirror 6 + Rust WASM（Diff/Merge 单一真源）

---

## 1. 范围边界（Scope）

### 1.1 MVP 必含功能（Phase 0 – Phase 5）
1. **多仓库桌面工作台**：打开/关闭/扫描本地仓库、最近仓库、多仓库工作区（支持 Multi-root 合并 Log 与同步分支控制）、macOS Overlay 融合标题栏、原生菜单栏（以 `ops/mainMenu.ts` 为蓝本）、Git Console 底部面板。
2. **Git Log & 历史浏览**：增量 Commit Graph（IntelliJ lane 配色、`LONG_EDGE_SIZE=30` / `VERY_LONG_EDGE_SIZE=1000` 长边折叠跳转、线性分支折叠）、多维过滤（Text/Regex/Branch/User/Date/Paths/Roots）、Graph/View 选项、Commit Details & Changed Files（含 `toParents` 与 `In N branches`）、GPG 签名列、多 Tab（Log / File History / Compare Refs）、独立 Blame 视图。
3. **独立 Diff Viewer**：Side-by-Side / Unified 切换、行内差异高亮（Phase 1 沿用 `diffAlign.ts` 前缀/后缀分词，Phase 4 升级为 `rebased-merge-wasm` ByWord）、折叠未修改上下文、语法高亮（CodeMirror 6）、`F7`/`Shift+F7` 块导航、大文件/二进制文件保护。
4. **Commit 工具链（无暂存区模式）**：基于 `git commit --only --pathspec-from-file=- --pathspec-file-nul` 的勾选文件精准提交、Amend（含基于 `amend! <hash>` + autosquash rebase 的历史 Commit Amend）、Commit Message History & Draft、Author / Sign-off / Extra Move Commit（临时 `GIT_INDEX_FILE`）、Changelists、Shelf（含 untracked files 与 Recently Deleted 回收站）、Stash / Unstash、Rollback、Add/Remove VCS、`.gitignore`、Create/Apply/Import Patch。
5. **悬浮 Branches Popup & 全套 Git Ops**：真正悬浮的 Branches Popup（搜索分支与动作、收藏、Recent、按目录/仓库分组、Ahead/Behind、Sync Control）、Push（Force Push / Push Tags / Hooks / Push Up To Here / Push Rejected 自动恢复）、Fetch / Pull、Update Project（Merge/Rebase + Smart Stash/Shelve）、Merge / Rebase / Interactive Rebase（支持普通 replace 与 `--rebase-merges` transform 双模式）、Reset HEAD、Cherry-pick / Revert / Undo Commit / Reword / Fixup / Squash / Drop、Git **2.38+** 无工作区改写（`merge-tree --write-tree --merge-base`：Drop/Extract Selected Changes、Add Commits to Remote Branch）、Remotes / Clone / Init / Unshallow、Worktrees 管理。
6. **全 Rust 三栏 Merge 与迭代冲突解决**：Conflicts 迭代对话框（Unresolved / Resolved 分组、Resolve All Simple Conflicts、Accept Yours/Theirs、Revert Resolution、Save and Close vs Accept and Finish）、独立原生 macOS 窗口的三栏 Merge 编辑器（Yours / Result / Theirs、Rebase/Stash/Shelf 冲突左右反置语义、曲线连接器、同步滚动、Gutter 操作、Magic Resolve、Undo/Redo 同步状态恢复、窗口关闭拦截安全落盘协议）。

### 1.2 显式剔除与延后项
| 类别 | 原模块 | 处理方式 | 原因 |
|---|---|---|---|
| **AI Commit** | `features/commit/ai.ts`, `aiEngine.ts` | **剔除** | 需求明确砍掉，减少网络密钥与 UI 复杂度 |
| **IDE 编辑器耦合** | `features/log/inlineBlame.ts`, `features/commit/decorations.ts`, `conflictEditor.ts`, `host/diffSource.ts`, `host/gitContent.ts` | **剔除/替代** | 独立桌面端无 IDE 编辑器上下文；由独立 Diff Viewer / Blame 视图替代 |
| **VS Code 主题与 mono 图标管线** | `src/webview/lib/vscode.css`, `scripts/gen-mono-icons.mjs`, `src/webview/lib/monoIcons.ts` | **整体剔除** | 独立客户端统一采用 IntelliJ New UI (`ij-dark` / `ij-light`) 跟随 macOS 系统外观；mono mask 仅服务于 vscode 外观 |
| **Local History** | `features/localHistory/*`, `webview/localHistory/*` | **延后至 Phase 6 可选** | 脱离编辑器后后台全量文件快照 IO 成本高，MVP 聚焦 Git 能力（保留 Git File History & Blame） |

---

## 2. 目标架构与 Cargo Workspace 设计

### 2.1 目录与 Crate 结构

```text
rebased-rs/
├── Cargo.toml                         # Cargo Workspace 根配置
├── package.json                       # pnpm 顶层脚本 (dev/build/test/gen-types/l10n-check/wasm)
├── LICENSE / NOTICE                   # Apache-2.0 与 IntelliJ Platform expui 图标版权声明
├── docs/
│   ├── PLAN.md                        # 本规划文档
│   └── CONTRACTS.md                   # Wave 0 冻结的 RPC 方法表、事件表与 DTO 契约
├── scripts/
│   ├── gen-types.sh                   # cargo test -p rebased-types 导出 TS + 漂移检查
│   └── l10n-check.mjs                 # 移植自原仓库的纯字面量 & 占位符严格校验脚本
├── crates/
│   ├── rebased-types/                 # 共享协议 DTO (serde + ts-rs -> web/src/types/generated.ts)
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── git.rs                 # Change, Ref, Remote, Stash, RepoInfo, Commit, CommitDetails, GraphRow
│   │       ├── log.rs                 # LogFilters, LogOptions, LogUiSettings, RowData, DetailsResult, FileDiffResult
│   │       ├── commit.rs              # CommitViewState, ChangeListInfo, ShelfInfo, StashInfo, CommitOptions
│   │       ├── branches.rs            # BranchesState, BranchesRepo, BranchRef, ActionItem, RefAddress, branchesTree
│   │       ├── merge.rs               # MergeChange, ChangeState, MergeInit, MergeProgress, MergeFinish, MergeSettings
│   │       ├── ops.rs                 # PushPlan, RebaseTodoItem, WorktreeInfo, ConflictContext, DialogPayloads
│   │       └── rpc.rs                 # RpcRequest, RpcResponse, AppEvent
│   ├── rebased-merge/                 # 纯 Rust Diff & 3-Way Merge 算法（无 IO、支持 native + wasm32）
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── intellij_diff.rs       # 移植 shared/intellijDiff.ts (Reindexer + MyersLCS)
│   │       ├── line_diff.rs           # 移植 shared/lineDiff.ts
│   │       ├── resolve.rs             # 移植 shared/mergeResolve.ts (ByWordRt, ByCharRt, ChunkOptimizer, Magic Resolve)
│   │       └── model.rs               # 移植 shared/mergeModel.ts (MergeModel, on_user_edit, apply/append/ignore/magic)
│   ├── rebased-merge-wasm/            # wasm-bindgen 薄封装 -> 输出到 web/src/wasm/pkg
│   │   └── src/lib.rs                 # 暴露同步函数给 CodeMirror 6 StateField.update & diff 高亮
│   ├── rebased-core/                  # 纯 Rust Git 业务核心（零 Tauri 依赖，可完整集成测试）
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── error.rs               # CoreError / GitError / CancelledError
│   │       ├── env.rs                 # macOS Login Shell 环境变量解析 (PATH / SSH_AUTH_SOCK / GNUPGHOME)
│   │       ├── exec.rs                # 异步 GitExecutor + CancellationToken + Git Console broadcast
│   │       ├── store/                 # SQLite (rusqlite bundled) 持久化 + Shelf 磁盘目录管理
│   │       │   ├── mod.rs
│   │       │   ├── migrations.rs
│   │       │   └── state.rs           # 工作区/仓库、Favorites、Changelists、Draft/History、Per-Repo Log/UI Settings
│   │       ├── repo/                  # 仓库模型与 FSEvents 监听
│   │       │   ├── mod.rs
│   │       │   ├── paths.rs           # realpath / symlink 规范化
│   │       │   ├── status.rs          # git status --porcelain=v2 -z 解析
│   │       │   ├── refs.rs            # git for-each-ref / remotes / stashes 解析
│   │       │   ├── watcher.rs         # notify (FSEvents) + 300ms debounce + 噪声过滤
│   │       │   ├── repository.rs      # Repository 缓存、batch() 挂起、detect_operation()
│   │       │   └── manager.rs         # RepositoryManager 多仓库管理与目录扫描
│   │       ├── graph.rs               # 移植 git/graph.ts (增量 GraphLayout + collapse + long edges)
│   │       ├── log/                   # Git Log 引擎（含原 log/index.ts 的多 Tab 编排）
│   │       │   ├── mod.rs
│   │       │   ├── filters.rs         # LogFilters -> git log CLI 参数构造
│   │       │   ├── stream.rs          # 流式 git log 解析器 (git/logStream.ts)
│   │       │   ├── model.rs           # 单仓/多仓合并分页模型 + gen 代际管理
│   │       │   ├── details.rs         # CommitDetails / Changes / toParents / containingBranches / GPG / webUrl
│   │       │   ├── file_diff.rs       # git diff / show -> FileDiffResult (hunks + 二进制/大文件保护)
│   │       │   ├── blame.rs           # git blame --porcelain 解析（独立 Blame 视图）
│   │       │   ├── in_memory.rs       # Git 2.38+ merge-tree 无工作区历史改写
│   │       │   └── service.rs         # 多 Tab LogService（移植 log/index.ts + logTab.ts）
│   │       ├── commit/                # Commit / Changelist / Shelf / Stash / Patch
│   │       │   ├── mod.rs
│   │       │   ├── changelists.rs
│   │       │   ├── shelf.rs           # patch + untracked blobs + 回收站 + silent shelve/unshelve
│   │       │   ├── git_ops.rs         # --only 勾选提交、commitMovements 临时 index、amend! autosquash、Rollback
│   │       │   ├── patch.rs           # Create / Apply / Reverse / Rebase-paths Patch
│   │       │   └── stash.rs           # Stash / Unstash / Stash Files Preview / Drop / Clear
│   │       ├── conflicts/             # 迭代式冲突解决控制器
│   │       │   ├── mod.rs
│   │       │   ├── session.rs         # per-file FileModel 会话、Resolve Simple、Accept & Finish、ours/theirs 反置
│   │       │   └── merge_window.rs    # 三栏修订读取 (:1/:2/:3 或 Stash/Shelf 上下文，含 Rebase 反置) + 标题生成
│   │       └── ops/                   # 分支、远程、Update、历史改写、Worktrees、主菜单模型
│   │           ├── mod.rs
│   │           ├── engine.rs          # Smart Checkout/Merge、Abort/Continue/Skip、冲突触发钩子
│   │           ├── branches.rs        # Branches 树状态 (branchesTree.ts)、Sync Control、全部 Branch/Tag Actions
│   │           ├── remote.rs          # Push / Push Rejected / Fetch / Pull / Remotes / Clone / Init / Unshallow
│   │           ├── update.rs          # Update Project (Merge/Rebase + Stash/Shelve) / Reset / Force-Pushed
│   │           ├── history.rs         # Merge / Rebase / Interactive Rebase (replace + transform) / Reset / Edit
│   │           ├── main_menu.rs       # 移植 ops/mainMenu.ts（驱动原生菜单栏与 Branches Popup 动作搜索）
│   │           └── worktrees.rs       # Worktree CRUD / Lock / Prune
│   └── rebased-cli/                   # Phase 5: 终端启动命令 `rebased [path]`
├── src-tauri/                         # Tauri 2 macOS 壳
│   ├── Cargo.toml
│   ├── tauri.conf.json                # macOS titleBarStyle: Overlay、Bundle Identifier、CSP
│   ├── capabilities/default.json      # Tauri 2 权限声明（dialog/clipboard/opener/window）
│   └── src/
│       ├── main.rs                    # 支持 --rebase-editor 子模式早退执行（免额外 helper 二进制）
│       ├── lib.rs                     # AppState 初始化与插件挂载
│       ├── menu.rs                    # 原生 macOS MenuBar + 快捷键绑定
│       ├── rpc.rs                     # 统一 RPC 路由（支持单连接挂载多命名空间 handler）
│       ├── windows.rs                 # 主窗口 / 独立 Merge 窗口（含关闭拦截握手） / 独立 Diff 窗口
│       └── events.rs                  # 订阅 rebased-core 事件并 emit 到对应 WebviewWindow
└── web/                               # Vite + Preact 10 + TypeScript + CodeMirror 6
    ├── package.json
    ├── vite.config.ts                 # 多页面入口: index.html (主窗口), merge.html (三栏合并), diff.html (独立Diff)
    ├── index.html / merge.html / diff.html
    ├── public/icons/                  # 从 vs-idea-gittool/media/icons 迁入的 expui SVG 图标
    ├── l10n/                          # 仅保留 bundle.l10n.zh-cn.json（英文为源码字面量 key）
    └── src/
        ├── types/generated.ts         # ts-rs 导出的类型定义（CI 漂移闸门保护）
        ├── lib/                       # 复用并适配原 webview/lib/*（删除 vscode.css & monoIcons.ts）
        │   ├── rpc.ts                 # Tauri invoke/listen 适配器（保持 call/send/on 契约兼容）
        │   ├── base.css               # IntelliJ New UI 样式基础 (ij-dark / ij-light)
        │   ├── components.tsx / icons.tsx / keys.ts / l10n.ts / menu.tsx / menuPlacement.ts / shortcutText.ts
        ├── shell/                     # 桌面工作台外壳
        │   ├── App.tsx                # 顶栏 + 多仓库 Tab + Split 主布局 + Console + Modal/Toast 宿主
        │   ├── TopToolbar.tsx         # macOS Overlay 拖拽区 + 仓库切换 + Branches Popup 按钮 + Update/Commit/Push/Fetch
        │   ├── BranchesPopup.tsx      # 真正的悬浮 Branches Popup（复用 commit/branchesTab 逻辑与快捷键）
        │   ├── GitConsole.tsx         # 底部可折叠 Git 命令日志流面板
        │   ├── ModalHost.tsx          # 悬浮模态 Dialog 宿主（支持多级弹窗栈、Esc / Cmd+Enter）
        │   ├── WelcomeView.tsx        # 空状态：打开仓库 / Clone / Init / 最近仓库列表
        │   └── SettingsModal.tsx      # 桌面应用设置面板
        ├── diff/                      # 独立 Diff & Blame 视图
        │   ├── DiffViewer.tsx         # CodeMirror 6 驱动的 Side-by-Side / Unified Diff
        │   ├── BlameView.tsx          # 独立文件 Blame 视图（点击行联动 Log）
        │   └── main.tsx               # 独立 Diff 窗口入口
        ├── log/                       # 迁移原 webview/log/*
        ├── commit/                    # 迁移原 webview/commit/*（移除 AI Commit）
        ├── merge/                     # 迁移原 webview/merge/*（对接 rebased-merge-wasm）
        └── dialog/                    # 迁移原 webview/dialog/*（改为悬浮模态组件）
```

### 2.2 关键架构决策与显式接口契约

#### 决策 A：`rebased-merge` Native + WASM 单一真源
- **原因**：原 `src/webview/merge/engine.ts:28-58` 在 CodeMirror 6 的 `StateField.update(value, tr)` 中**同步**重建 `MergeModel` 并倒序（`edits.reverse()`）调用 `onUserEdit(line1, line2, shift)`，且通过 `invertedEffects` 绑定原生 Undo/Redo。异步 IPC 无法满足同步事务。
- **方案**：`crates/rebased-merge` 保持零 IO、支持 `wasm32-unknown-unknown`；Native 供 `rebased-core` 后端使用，WASM（`crates/rebased-merge-wasm`）供前端 `engine.ts` 同步调用。
- **UTF-8 / UTF-16 边界**：行级编辑（`LineEdit`）统一 0-based 行号；行内字符高亮（`Region.inner`）在 WASM 出口显式转换为 UTF-16 code units。

#### 决策 B：统一 JSON-RPC、多命名空间挂载与单一类型生成源
- **RPC 原语兼容**：前端 `web/src/lib/rpc.ts` 保持 `call(method, params)` / `send(method, params)` / `on(event, cb)` / `persisted` / `persist` 签名不变，底层替换为 Tauri `invoke('rpc', { scope, method, params })` + `listen('rpc:evt', ...)`。
- **多命名空间 handler 支持**：复刻原 `CommitViewBridge`（`src/context.ts:5-16`）能力，`src-tauri/src/rpc.rs` 允许单一连接/窗口同时订阅多个命名空间（如主窗口挂载 `app.*` / `commit.*` / `branches.*` / `log.*` / `ops.*`），避免跨特性硬拆。
- **状态持久化边界（明确分层）**：
  - 原 host 侧 `workspaceState` / `globalState`（per-repo Log filters/options、Commit draft、Message History、Favorites、Changelists、LogUiSettings、MergeSettings、最近仓库）→ **全部落 Rust SQLite (`rebased-core/src/store/`)**。
  - 原 webview 侧 `persisted/persist`（仅面板 splitter 宽度、临时折叠态）→ **`localStorage`（按 window/scope 前缀隔离）**。
- **类型单一生成源 + CI 漂移闸门（ts-rs 正确用法）**：
  - `ts-rs` 在 `cargo test` 阶段（非编译期）通过 `TS_RS_EXPORT_DIR` 导出类型到 `web/src/types/generated.ts`。
  - 提供 `scripts/gen-types.sh`（接入 `pnpm gen-types`、`pnpm build` 前置）并在校验脚本中执行 `cargo test -p rebased-types export_bindings && git diff --exit-code web/src/types/generated.ts` 作为防漂移闸门。
  - DTO 约定：时间戳/整数统一使用 `u32`/`i32`/`f64` 或显式 `#[ts(type = "number")]`（避免 `i64` 生成 `bigint`）；避免 `ts-rs` 受限的复杂 `#[serde(tag)]` 嵌套。

#### 决策 C：Git 引擎策略与关键机制忠实复刻
1. **统一异步 `git` CLI（Phase 1–4）+ 按需 `gix` 提速（Phase 5）**：
   - `exec.rs` 注入全局参数 `-c core.quotepath=false -c color.ui=false -c log.showSignature=false` 及环境变量 `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C`, `LANG=C`。
2. **无暂存区勾选提交（严格对齐 `gitOps.ts:35-64`）**：
   - 不做“拷贝 index 再同步回主 index”的脆弱方案！
   - 常规提交：仅先将 unversioned/unmerged 路径 `git add --pathspec-from-file=- --pathspec-file-nul`，再用 **`git commit --only --pathspec-from-file=- --pathspec-file-nul`** 精准提交勾选路径；
   - Merge / Cherry-pick / Revert 期退化为 `git add -A <paths>` + 常规 `git commit`；空 paths 非 amend 走 `--allow-empty`；
   - 临时 `GIT_INDEX_FILE` 仅用于 **`commitMovements`（Extra Move Commit）** 与 **`createPatch`（Shelf/Patch）**；
   - **Amend 历史 commit**（`gitOps.ts:94-100`）：先用 `amend! <hash>\n\n<message>` 提交，再运行 `git -c sequence.editor=: rebase -i --autosquash --autostash <hash>~1`（`GIT_SEQUENCE_EDITOR=':' GIT_EDITOR=':'`）。
3. **Interactive Rebase Helper 契约（对齐 `ops/engine.ts:601-724`）**：
   - 复用主二进制 `rebased-rs --rebase-editor <spec-json> <todo-file>` 早退子模式（不依赖 Node/Electron），注入 `GIT_SEQUENCE_EDITOR` + `GIT_EDITOR=':'`。
   - 同时支持 **replace 模式**（常规覆盖 todo）与 **transform 模式**（`--rebase-merges` 时保留 git 生成的 `label`/`reset`/`merge` 行，仅改写对应 pick 指令、忽略重排）。
   - Reword / Squash message 通过 todo 中的 `exec git commit --amend --allow-empty --no-verify -F <msg-file>` 无交互完成。

#### 决策 D：macOS 专项设计与 Merge 窗口关闭握手契约
1. **Login Shell 环境继承（`env.rs`）**：启动时执行 `$SHELL -ilc 'env -0'`（2s 超时 + `/opt/homebrew/bin:/usr/local/bin` 兜底），提取 `PATH`、`SSH_AUTH_SOCK`、`GNUPGHOME` 注入子进程。
2. **Overlay 标题栏**：`titleBarStyle: "Overlay"` + `hiddenTitle: true`，顶部工具栏左侧预留 `76px` 避让红黄绿灯，`data-tauri-drag-region` 覆盖空白区。
3. **Merge 窗口关闭拦截请求-应答契约**：
   - 当用户点击红灯或按 `Cmd+W` 关闭迭代模式的 Merge 窗口时，Tauri `on_window_event(CloseRequested)` 调用 `api.prevent_close()`；
   - Host 向该窗口 emit `merge:closeRequested { sessionId }`；
   - 前端读取当前 CodeMirror 文档和 `ChangeState[]`，invoke `rpc(merge:<sessionId>, 'flushAndClose', MergeFinish)`；
   - Host 落盘进度（`Save and Close`）后再调用 `window.destroy()`，彻底消除关窗竞态丢数据。
4. **CSP 注意**：`tauri.conf.json` 生产 CSP 在 `script-src` 显式允许 `'wasm-unsafe-eval'`（WKWebView 实例化本地 WASM 必需）。

---

## 3. 原代码库精确迁移映射表

### 3.1 后端逻辑（`vs-idea-gittool/src` → Rust Crates）

| 原文件路径 | 目标 Rust 模块 | 改造说明 |
|---|---|---|
| `src/shared/types.ts`, `*Protocol.ts`, `branchesTree.ts` | `crates/rebased-types/src/*.rs` | `serde` + `ts-rs` 统一导出（`scripts/gen-types.sh` + CI 漂移闸门） |
| `src/shared/intellijDiff.ts`, `lineDiff.ts` | `crates/rebased-merge/src/{intellij_diff,line_diff}.rs` | 完整移植 MyersLCS / Reindexer / LineDiff |
| `src/shared/mergeResolve.ts`, `mergeModel.ts` | `crates/rebased-merge/src/{resolve,model}.rs` | 完整移植 ByWord/Magic Resolve/MergeModel，通过 `rebased-merge-wasm` 同步服务前端 |
| `src/git/exec.ts` | `crates/rebased-core/src/exec.rs` | `tokio::process::Command` + `LC_ALL=C`/`LANG=C` + Console broadcast |
| `src/git/paths.ts`, `repository.ts`, `manager.ts` | `crates/rebased-core/src/repo/*.rs` | realpath/status/refs/FSEvents watcher/Repository/Manager |
| `src/git/graph.ts` | `crates/rebased-core/src/graph.rs` | 增量 `GraphLayout` + collapse + `LONG_EDGE_SIZE=30`/`1000` |
| `src/git/logStream.ts`, `features/log/{index,logTab,filters,model,details,fileDiff,compare,inMemory,startup,util}.ts` | `crates/rebased-core/src/log/*.rs` | 多 Tab `LogService` + 流式解析 + Git 2.38+ `in_memory` |
| `src/features/log/annotate.ts` | `crates/rebased-core/src/log/blame.rs` | 独立 Blame 数据服务 |
| `src/features/commit/{changelists,shelf,gitOps,patchCommits,patchDialog,view}.ts` | `crates/rebased-core/src/commit/*.rs` | `--only` 提交、`amend!` autosquash、`commitMovements`、Shelf、Stash、Patch |
| `src/features/commit/{conflicts,mergeTool}.ts` | `crates/rebased-core/src/conflicts/*.rs` + `src-tauri/src/windows.rs` | 迭代冲突控制器（含 Rebase/Stash 反置）+ 独立 Merge 窗口 |
| `src/features/ops/{engine,branches,branchActions,branchesTab,remote,update,history,worktrees,changes,common,mainMenu,icons}.ts` | `crates/rebased-core/src/ops/*.rs` | 全套 Git Ops + `main_menu.rs` 菜单动作源 |
| `src/host/{webviewHost,dialog,ui,output,popOut,l10n}.ts` | `src-tauri/src/{rpc,windows,events,menu}.rs` | Tauri 2 命令/窗口/事件/菜单映射 |

### 3.2 前端界面与全部 Dialog 清单（`vs-idea-gittool/src/webview` → `web/src`）

| 模块 | 原文件清单 | 目标位置 | 改造要点 |
|---|---|---|---|
| **共享组件库** | `lib/{base.css,components.tsx,icons.tsx,keys.ts,l10n.ts,menu.tsx,menuPlacement.ts,rpc.ts}`, `shared/shortcutText.ts` | `web/src/lib/` | 替换 `rpc.ts` 为 Tauri 桥接；**删除 `vscode.css` & `monoIcons.ts`**；`l10n` 仅留 `bundle.l10n.zh-cn.json` + `l10n-check.mjs` |
| **Log 视图** | `log/{main,store,table,graph,refs,branches,changes,filterBar,menus,diffView,diffAlign,log.css,diffView.css}` | `web/src/log/` | 改为可多实例挂载 `<LogTabView tabId={...} />` |
| **Commit 视图** | `commit/{main,commitTab,commitPanel,changesTree,shelfTab,stashTab,branchesTab,diffPreview,format,commit.css}` | `web/src/commit/` | 移除 AI 按钮；`branchesTab` 复用到悬浮 `<BranchesPopup />` |
| **Merge 窗口** | `merge/{main,controller,engine,theme,merge.css}` | `web/src/merge/` | 独立 `merge.html` 入口；调用 `rebased-merge-wasm`（保留 `edits.reverse()` 顺序）；接入关闭拦截握手 |
| **通用 & 业务 Dialogs** | `dialog/{frame,registry,dialog.css}`, `dialogs/confirm.tsx`, `dialogs/commit/*`, `dialogs/log/*`, `dialogs/ops/*` | `web/src/dialog/` | 升级为 `ModalHost` 悬浮模态窗，覆盖全部 20+ 弹窗（Rollback/Shelve/Unshelve/CreatePatch/Stash/Unstash/Conflicts/EditMessage/Push/PushRejected/Update/Pull/Fetch/Merge/Rebase/InteractiveRebase/Reset/NewBranch/Tag/Checkout/Remotes/Clone/Worktree） |

---

## 4. 详细分阶段实施计划与并行 Wave 编排

### 4.1 并行协作规范（Multi-Pi Worker 执行原则）
1. **文件所有权互斥**：每个 `pi` worker 仅允许写自己名下文件；公共入口/根配置在 Wave 0 冻结。
2. **契约先行**：Wave 0 产出 `docs/CONTRACTS.md`（完整 RPC 方法表、事件名、scope 规则、DTO JSON 样例），所有并行 worker 严格遵守。
3. **开发与验收纪律**：每个 worker 加载 `df-dev` skill，交付前必须保证所属 crate/web 子集编译与测试全绿；禁止 `git commit/push`、禁止 `rm -rf`、禁止私启子 agent；每个 Wave 汇合后由主脑 Agy（或独立 `df-review` pi）做实证复核与全量门禁测试再提交。

---

### Wave 0（串行，单 worker）：脚手架与接口契约冻结
- **独占文件**：根 `Cargo.toml`、`package.json`、`LICENSE`、`NOTICE`、`src-tauri/{Cargo.toml,tauri.conf.json,capabilities/default.json,src/main.rs}`、`web/{package.json,vite.config.ts,tsconfig.json,index.html,merge.html,diff.html}`、`crates/*/Cargo.toml` 及各 crate 空 `lib.rs`/`mod.rs` 骨架、`docs/CONTRACTS.md`。
- **交付 DoD**：
  - `cargo check --workspace` 编译通过；
  - `pnpm --dir web typecheck && pnpm --dir web build` 通过；
  - `docs/CONTRACTS.md` v1 明确冻结 `app.*` / `log.*` / `commit.*` / `branches.*` / `ops.*` / `merge.*` 命名空间与核心 DTO 签名。

---

### Wave 1（Phase 0，5 路并行）：协议、核心基础设施、Tauri 壳、Web 外壳与资产库

| Worker | 独占文件所有权 | 核心交付与验收 |
|---|---|---|
| **P0-A 协议与类型** | `crates/rebased-types/**`, `web/src/types/generated.ts`, `scripts/gen-types.sh` | 实现基础 DTO（`git.rs`, `rpc.rs`, `log.rs`, `commit.rs`, `branches.rs`, `merge.rs`, `ops.rs`），配通 `ts-rs` 导出与漂移校验脚本；`cargo test -p rebased-types` 绿 |
| **P0-B Core 基础设施** | `crates/rebased-core/src/{lib.rs,error.rs,env.rs,exec.rs}`, `crates/rebased-core/src/store/**` | macOS `env.rs`（含单测）、`GitExecutor`（`LC_ALL=C`/`LANG=C` + Console broadcast + 取消令牌）、SQLite schema v1 与迁移单测；`cargo test -p rebased-core` 绿 |
| **P0-C Tauri 壳** | `src-tauri/src/{lib.rs,rpc.rs,windows.rs,events.rs,menu.rs}` | 统一多命名空间 RPC 分发、`app.*` 基础命令（打开/列表仓库、设置、主题）、原生 macOS MenuBar、事件转发与窗口几何记录骨架 |
| **P0-D Web 外壳与 RPC** | `web/src/lib/rpc.ts`, `web/src/shell/**` | 兼容原 `call/send/on/persisted/persist` 的 Tauri 桥接；Overlay 融合 `TopToolbar`、`WelcomeView`、可折叠 `GitConsole`、`ModalHost`、Toast/Progress、系统深浅色联动与 `<LogTabView>`/`<CommitPanel>` 占位挂载 |
| **P0-E 资产与基础组件库** | `web/public/icons/**`, `web/l10n/**`, `scripts/l10n-check.mjs`, `web/src/lib/{base.css,components.tsx,icons.tsx,keys.ts,l10n.ts,menu.tsx,menuPlacement.ts,shortcutText.ts}` | 迁入 1156 个 expui SVG 图标与 `bundle.l10n.zh-cn.json`；**彻底剔除 `vscode.css` & `monoIcons.ts`**；`l10n-check.mjs` 校验通过 |

- **Wave 1 集成 DoD**：`pnpm tauri dev` 在 macOS 打开窗口，Overlay 标题栏与深浅色跟随系统正常；可选择打开本地 Git 仓库并在底部 Git Console 实时显示 `git` 命令；重启 App 从 SQLite 自动恢复仓库列表；`gen-types` 漂移检查与 `l10n-check` 全绿。

---

### Wave 2（Phase 1，5 路并行）：多仓库监听 + Git Log Graph + 独立 Diff & Blame

| Worker | 独占文件所有权 | 核心交付与验收 |
|---|---|---|
| **P1-A 仓库模型与监听** | `crates/rebased-core/src/repo/**` | `paths.rs`（移植 `repoPaths.test.ts`）、`status.rs`（porcelain v2 `-z`）、`refs.rs`（for-each-ref/remotes/stashes）、`repository.rs`（`batch()`/`detect_operation()`）、`watcher.rs`（FSEvents + 300ms debounce + 噪声过滤 + 防风暴验证）、`manager.rs` |
| **P1-B Graph + Log 流与过滤** | `crates/rebased-core/src/graph.rs`, `crates/rebased-core/src/log/{stream.rs,filters.rs}` | 增量 `GraphLayout`（含 `LONG_EDGE_SIZE=30/1000` 与 `collapse`）、流式 `git log` 解析、全量 `LogFilters` 构造；1:1 移植 `graph.test.ts`、`logStream.test.ts`、`logFilters.test.ts` 全绿 |
| **P1-C Log 服务与 Diff/Blame** | `crates/rebased-core/src/log/{model.rs,details.rs,file_diff.rs,blame.rs,in_memory.rs,service.rs}` | 多仓归并分页 `LogModel`（`gen` 防错乱）、`DetailsResult`（含 `toParents`/branches/GPG/webUrl）、`FileDiffResult`、`git blame --porcelain`、Git 2.38+ `in_memory.rs`（移植 `logInMemory.test.ts`）、注册 `log.*` RPC |
| **P1-D Log 前端** | `web/src/log/**` | 迁移 13 个文件并升级为可多实例 `<LogTabView />`（支持 Log / File History / Compare Refs 多 Tab、完整 FilterBar 与右键菜单） |
| **P1-E Diff & Blame 前端** | `web/src/diff/**`, `diff.html` 入口逻辑 | CodeMirror 6 完整 Side-by-Side / Unified `DiffViewer`（Phase 1 沿用 `diffAlign.ts` 前缀/后缀高亮，避免提前耦合 WASM）+ `BlameView`（时间/作者着色条，点击联动 Log） |

- **Wave 2 集成 DoD**：打开真实大仓库可秒开 Log Graph、全部过滤与 Graph 选项正常；双击变更打开语法高亮 Diff；右键文件打开 File History 与 Blame；外部终端 `git commit`/`checkout` 在 500ms 内通过 FSEvents 刷新且无刷新风暴（附计时验证）。

---

### Wave 3（Phase 2，并行）：Commit 工作流（无暂存区提交 / Changelists / Shelf / Stash / Patch）
- **Rust 侧（可拆 2 worker）**：
  - `P2-A`：`commit/{changelists.rs, git_ops.rs}`（`--only --pathspec-from-file=- --pathspec-file-nul` 勾选提交、merge 期退化、`commitMovements` 临时 index、`amend!` + `rebase -i --autosquash --autostash` 历史 Amend、Rollback/Add/Remove/`.gitignore`；移植 `commit.test.ts`、`commitGaps.test.ts`）。
  - `P2-B`：`commit/{shelf.rs, stash.rs, patch.rs}`（Shelf patch + untracked blobs + Recently Deleted + `shelveSilently`/`unshelveSilently`、Stash/Unstash/预览/Drop/Clear、Create/Apply/Reverse/RebasePaths Patch；移植 `shelf.test.ts`）。
- **Web 侧（`P2-C`）**：迁移 `web/src/commit/*`（彻底移除 AI Commit）与 Commit 系列 Dialogs（Rollback/Shelve/Unshelve/CreatePatch/Stash/Unstash/Confirm），联动 Diff Preview 与拖拽 Changelist。
- **Wave 3 DoD**：`cargo test -p rebased-core commit` 全绿；端到端完成 Changelist 勾选提交、Amend（HEAD 与历史 commit）、Shelve/Unshelve（含 untracked）、Stash 与 Patch 全流程。

---

### Wave 4（Phase 3，并行）：悬浮 Branches Popup + 远程同步 + Update Project + 历史改写 & Worktrees
- **Rust 侧（可拆 2 worker）**：
  - `P3-A`：`ops/{engine.rs, branches.rs, main_menu.rs, worktrees.rs}`（Smart Checkout/Merge、Abort/Continue/Skip、Branches 树与多仓 Sync Control、全套 Branch/Tag Actions、Worktree CRUD）。
  - `P3-B`：`ops/{remote.rs, update.rs, history.rs}` + `src-tauri/src/main.rs --rebase-editor`（Push / Force with lease / Push Rejected 恢复 / Fetch / Pull / Remotes / Clone / Init / Unshallow、Update Project + Smart Stash/Shelve、Interactive Rebase 的 replace + `--rebase-merges` transform 双模式与 `exec amend` reword、Reset/Cherry-pick/Revert/Undo/Fixup/Squash/Drop）。
- **Web 侧（`P3-C`）**：实现真正悬浮的 `<BranchesPopup />`（快捷键呼出、搜索分支与动作、收藏与子菜单）+ 迁移全部 Ops Dialogs 与 Worktrees 面板。
- **Wave 4 DoD**：移植 `ops-engine.test.ts`、`ops-gaps.test.ts`、`branchActions.test.ts` 全绿；实测 Interactive Rebase（含普通与带 merge 提交分支）、Push Rejected 一键恢复、Update Project 自动 Shelve/Unshelve 与多仓同步切分支。

---

### Wave 5（Phase 4，并行）：全 Rust 三栏 Merge（Native + WASM）+ Conflicts 会话 + 独立 Merge 窗口
- **Rust 算法侧（`P4-A`）**：
  - 实现 `crates/rebased-merge`（`intellij_diff.rs`, `line_diff.rs`, `resolve.rs`, `model.rs`）与 `crates/rebased-merge-wasm`；
  - 1:1 移植 `lineDiff.test.ts`、`mergeModel.test.ts`（44+ asserts）、`mergeResolve.test.ts` 并**补写 ByWordRt / ChunkOptimizer / Magic Resolve / CJK+Emoji UTF-16 专项单测**。
- **Rust 冲突会话与窗口侧（`P4-B`）**：
  - 实现 `rebased-core/src/conflicts/{session.rs, merge_window.rs}`（per-file `FileModel`、Resolve All Simple Conflicts 走 `MergeModel::resolve_all_changes_automatically`、二进制/删除-修改处理、**Rebase 与 Stash/Shelf 冲突左右与 ours/theirs 反置语义**、CRLF 保留、全部解决后自动 commit/continue）。
  - 在 `src-tauri/src/windows.rs` 实现独立 Merge 窗口与 `closeRequested -> flushAndClose -> destroy` 关窗握手协议。
- **Web 侧（`P4-C`）**：
  - 迁移 `web/src/dialog/commit/conflictsDialog.tsx` 与 `web/src/merge/*`（接 `rebased-merge-wasm`，保留 `edits.reverse()` 与 Undo/Redo 状态同步），同时把 Phase 1 的 `DiffViewer` 升级为 `rebased-merge-wasm` ByWord 词级高亮。
- **Wave 5 DoD**：`cargo test -p rebased-merge` 全绿；端到端实测 Merge 冲突、**Rebase 冲突（验证左右侧与 ours/theirs 正确互换）**、Smart Checkout Stash 冲突、二进制冲突与半合并关窗续接。

---

### Wave 6（Phase 5）：macOS 原生打磨、CLI、性能（`gix` 热路径）与 `.dmg` 打包
- [ ] `crates/rebased-cli`（终端 `rebased .` 单实例唤起）与外部工具联动（Finder / Ghostty / iTerm2 / Cursor / VS Code / Zed / GitHub）。
- [ ] macOS 快捷键全套精调与原生菜单动态启用/禁用状态同步。
- [ ] 基准脚本（`hyperfine` + 启动首绘埋点）实测大仓库性能，按剖析结果对高频只读热路径接入 `gix`。
- [ ] `.icns` 图标与 `pnpm tauri build --target aarch64-apple-darwin` `.dmg` 打包验证（脱离终端双击启动可正常 SSH/GPG/Homebrew Git）。

### Phase 6（Post-MVP 可选）
- 可选 Local History、Windows/Linux 跨平台构建、PR 状态快捷查看。

---

## 5. 测试与等价性验证矩阵

| 测试层级 | 工具 | 对照原仓库测试与补充重点 |
|---|---|---|
| **Merge/Diff 算法黄金等价** | `cargo test -p rebased-merge` | 移植 `lineDiff.test.ts`、`mergeModel.test.ts`（44 asserts）、`mergeResolve.test.ts` + 补写 ByWord/MagicResolve/CJK+Emoji UTF-16 专项测试 |
| **WASM 同步桥接** | `wasm-pack test` / Vitest | 验证 `edits.reverse()` 多区间输入、UTF-16 行内高亮偏移、CodeMirror 6 Undo/Redo 状态原子恢复 |
| **Git 引擎真仓集成** | `cargo test -p rebased-core` (`TempDir`) | 移植 `repoPaths`, `graph`, `logStream`, `logFilters`, `logInMemory`, `commit`（`resolveSimpleConflict` 改写为 MergeModel 语义）, `commitGaps`, `shelf`, `ops-engine`, `ops-gaps`, `branchActions` |
| **类型与国际化闸门** | `scripts/gen-types.sh` + `scripts/l10n-check.mjs` | 每次改动强校验 TS 生成物零漂移 + `t()`/`translate()` 纯字面量与 `{n}` 占位符一致 |
| **前端行为与视觉回归** | Vitest + Playwright (Mock RPC) | 覆盖原 `conflictUi`, `logGaps`, `logHost`, `logStartup`, `menuPlacement`, `l10n`, `diffPreview` 行为测试及暗/亮色截图 |

---

## 6. 关键技术风险与规避清单

| 风险点 | 规避策略 |
|---|---|
| **macOS `.app` 启动丢失 PATH/SSH** | `env.rs` 主动解析 login shell 环境 + 常见路径兜底 + Settings 可手填 `gitPath` |
| **FSEvents 刷新风暴** | `--no-optional-locks` + 过滤 `objects/`/`*.lock`/`FETCH_HEAD`/`logs/` + `batch()` 挂起 + 300ms debounce + Wave 2 真仓验证 |
| **无暂存区提交误伤未勾选文件** | 严格复刻 `--only --pathspec-from-file=- --pathspec-file-nul` 路径（不魔改临时 index 拷贝），全覆盖真仓集成测试 |
| **Rebase 冲突左右颠倒** | 严格复刻 `conflicts.ts` 的 `reverse` 语义（`:3` 为 Yours，acceptInGit 时 ours/theirs 互换），列入 Phase 4 强制验收项 |
| **Interactive Rebase 破坏 Merge 提交** | `--rebase-editor` 子模式同时支持 replace 与 `--rebase-merges` transform，reword 走 `exec git commit --amend -F` |
| **Merge 窗口关闭丢进度** | Tauri `CloseRequested` `prevent_close()` → `merge:closeRequested` → `flushAndClose` → `destroy()` 握手协议 |
| **ts-rs 前后端静默漂移** | `scripts/gen-types.sh` 绑定构建流 + `git diff --exit-code web/src/types/generated.ts` 闸门 |
| **UTF-8 / UTF-16 偏移错位** | 行级用 0-based 行号，行内字符偏移在 `rebased-merge-wasm` 出口转 UTF-16 + 专项测试 |
| **开源许可合规** | 仓库根目录保留 `Apache-2.0` `LICENSE` 与原 `NOTICE`（注明 IntelliJ Platform 图标与 `vs-idea-gittool` 来源） |

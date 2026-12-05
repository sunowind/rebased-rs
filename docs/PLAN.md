# rebased-rs 详细架构与重构实施计划

> **参考源码基准**：`/Users/jianxiao/Project/personal/vendor/vs-idea-gittool`（v0.5.0，Apache-2.0）
> **目标形态**：macOS 优先的轻量级独立 Git 桌面客户端（对标 Rebased / IntelliJ Git 工作流）
> **核心技术选型**：Tauri 2 + Rust（Cargo Workspace）+ Vite / Preact 10 / CodeMirror 6 + Rust WASM（Diff/Merge 单一真源）

---

## 1. 范围边界（Scope）

### 1.1 MVP 必含功能（Phase 0 – Phase 5）
1. **多仓库桌面工作台**：打开/关闭/扫描本地仓库、最近仓库、多仓库工作区（支持 Multi-root 合并 Log 与同步分支控制）、macOS Overlay 融合标题栏、原生菜单栏、Git Console 底部面板。
2. **Git Log & 历史浏览**：增量 Commit Graph（IntelliJ lane 配色、长边折叠/跳转、线性分支折叠）、多维过滤（Text/Regex/Branch/User/Date/Paths/Roots）、Graph/View 选项、Commit Details & Changed Files（含 `toParents` 与 `In N branches`）、GPG 签名列、多 Tab（Log / File History / Compare Refs）、独立 Blame 视图。
3. **独立 Diff Viewer**：Side-by-Side / Unified 切换、行内 word diff 高亮、折叠未修改上下文、语法高亮（CodeMirror 6）、`F7`/`Shift+F7` 块导航、大文件/二进制文件保护。
4. **Commit 工具链（无暂存区模式）**：勾选文件精准提交（不污染原有暂存区）、Amend（含对历史 commit amend）、Commit Message History & Draft、Author / Sign-off / Extra Move Commit、Changelists、Shelf（含 untracked files 与 Recently Deleted 回收站）、Stash / Unstash、Rollback、Add/Remove VCS、`.gitignore`、Create/Apply/Import Patch。
5. **悬浮 Branches Popup & 全套 Git Ops**：真正悬浮的 Branches Popup（搜索分支与动作、收藏、Recent、按目录/仓库分组、Ahead/Behind、Sync Control）、Push（Force Push / Push Tags / Hooks / Push Up To Here / Push Rejected 自动恢复）、Fetch / Pull、Update Project（Merge/Rebase + Smart Stash/Shelve）、Merge / Rebase / Interactive Rebase、Reset HEAD、Cherry-pick / Revert / Undo Commit / Reword / Fixup / Squash / Drop、Git 2.40+ 无工作区改写（Drop/Extract Selected Changes、Add Commits to Remote Branch）、Remotes / Clone / Init / Unshallow、Worktrees 管理。
6. **全 Rust 三栏 Merge 与迭代冲突解决**：Conflicts 迭代对话框（Unresolved / Resolved 分组、Resolve All Simple Conflicts、Accept Yours/Theirs、Revert Resolution、Save and Close vs Accept and Finish）、独立原生 macOS 窗口的三栏 Merge 编辑器（Yours / Result / Theirs、曲线连接器、同步滚动、Gutter 操作、Magic Resolve、Undo/Redo 同步状态恢复、Stash/Shelf 冲突上下文）。

### 1.2 显式剔除与延后项
| 类别 | 原模块 | 处理方式 | 原因 |
|---|---|---|---|
| **AI Commit** | `features/commit/ai.ts`, `aiEngine.ts` | **剔除** | 需求明确砍掉，减少网络密钥与 UI 复杂度 |
| **IDE 编辑器耦合** | `features/log/inlineBlame.ts`, `features/commit/decorations.ts`, `conflictEditor.ts`, `host/diffSource.ts`, `host/gitContent.ts` | **剔除/替代** | 独立桌面端无 IDE 编辑器上下文；由独立 Diff Viewer / Blame 视图替代 |
| **VS Code 主题适配** | `src/webview/lib/vscode.css` | **剔除** | 独立客户端直接采用 IntelliJ New UI (`ij-dark` / `ij-light`) 跟随 macOS 系统外观 |
| **Local History** | `features/localHistory/*`, `webview/localHistory/*` | **延后至 Phase 6 可选** | 脱离编辑器后后台全量文件快照 IO 成本高，MVP 聚焦 Git 能力（保留 Git File History & Blame） |

---

## 2. 目标架构与 Cargo Workspace 设计

### 2.1 目录与 Crate 结构

```text
rebased-rs/
├── Cargo.toml                         # Cargo Workspace 根配置
├── package.json                       # pnpm workspace / 顶层脚本 (dev/build/test/wasm)
├── NOTICE                             # 保留 Apache-2.0 与 IntelliJ expui 图标声明
├── docs/
│   └── PLAN.md                        # 本规划文档
├── crates/
│   ├── rebased-types/                 # 共享协议 DTO (serde + ts-rs 生成 web/src/types/generated.ts)
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── git.rs                 # Change, Ref, Remote, Stash, RepoInfo, Commit, CommitDetails, GraphRow
│   │       ├── log.rs                 # LogFilters, LogOptions, LogUiSettings, RowData, DetailsResult, FileDiffResult
│   │       ├── commit.rs              # CommitViewState, ChangeListInfo, ShelfInfo, StashInfo, CommitOptions
│   │       ├── branches.rs            # BranchesState, BranchesRepo, BranchRef, ActionItem, RefAddress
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
│   │       ├── env.rs                 # macOS Login Shell 环境变量解析 (PATH / SSH_AUTH_SOCK / GPG)
│   │       ├── exec.rs                # 异步 GitExecutor + CancellationToken + Git Console broadcast
│   │       ├── store/                 # SQLite (rusqlite bundled) 持久化 + Shelf 磁盘目录管理
│   │       │   ├── mod.rs
│   │       │   ├── migrations.rs
│   │       │   └── state.rs           # 工作区/仓库、Favorites、Changelists、Draft/History、Settings
│   │       ├── repo/                  # 仓库模型与 FSEvents 监听
│   │       │   ├── paths.rs           # realpath / symlink 规范化
│   │       │   ├── status.rs          # git status --porcelain=v2 -z 解析
│   │       │   ├── refs.rs            # git for-each-ref / remotes / stashes 解析
│   │       │   ├── watcher.rs         # notify (FSEvents) + 300ms debounce + 噪声过滤
│   │       │   ├── repository.rs      # Repository 缓存、batch() 挂起、detect_operation()
│   │       │   └── manager.rs         # RepositoryManager 多仓库管理与目录扫描
│   │       ├── graph.rs               # 移植 git/graph.ts (增量 GraphLayout + collapse + long edges)
│   │       ├── log/                   # Git Log 引擎
│   │       │   ├── filters.rs         # LogFilters -> git log CLI 参数构造
│   │       │   ├── stream.rs          # 流式 git log 解析器 (git/logStream.ts)
│   │       │   ├── model.rs           # 单仓/多仓合并分页模型 + gen 代际管理
│   │       │   ├── details.rs         # CommitDetails / Changes / toParents / containingBranches / GPG / webUrl
│   │       │   ├── file_diff.rs       # git diff / show -> FileDiffResult (hunks + 二进制/大文件保护)
│   │       │   ├── blame.rs           # git blame --porcelain 解析（独立 Blame 视图）
│   │       │   └── in_memory.rs       # Git 2.40+ 无工作区历史改写 (Drop/Extract Changes, Add to Remote)
│   │       ├── commit/                # Commit / Changelist / Shelf / Stash / Patch
│   │       │   ├── changelists.rs
│   │       │   ├── shelf.rs           # patch + untracked blobs + 回收站 + silent shelve/unshelve
│   │       │   ├── git_ops.rs         # 临时 GIT_INDEX_FILE 勾选提交、Amend、Rollback、Add/Remove/.gitignore
│   │       │   ├── patch.rs           # Create / Apply / Reverse / Rebase-paths Patch
│   │       │   └── stash.rs           # Stash / Unstash / Stash Files Preview / Drop / Clear
│   │       ├── conflicts/             # 迭代式冲突解决控制器
│   │       │   ├── session.rs         # 每文件 MergeModel 进度会话、Resolve Simple、Accept & Finish
│   │       │   └── merge_window.rs    # 三栏修订读取 (:1/:2/:3 或 Stash/Shelf 冲突上下文) + 标题生成
│   │       └── ops/                   # 分支、远程、Update、历史改写、Worktrees
│   │           ├── engine.rs          # Smart Checkout/Merge、Abort/Continue/Skip、冲突触发钩子
│   │           ├── branches.rs        # Branches 树状态、Sync Control、全部 Branch/Tag Actions
│   │           ├── remote.rs          # Push / Push Rejected / Fetch / Pull / Remotes / Clone / Init / Unshallow
│   │           ├── update.rs          # Update Project (Merge/Rebase + Stash/Shelve) / Reset / Force-Pushed
│   │           ├── history.rs         # Merge / Rebase / Interactive Rebase / Reset / Cherry-pick / Revert / Edit
│   │           └── worktrees.rs       # Worktree CRUD / Lock / Prune
│   └── rebased-cli/                   # Phase 5: 终端启动命令 `rebased [path]`
├── src-tauri/                         # Tauri 2 macOS 壳
│   ├── Cargo.toml
│   ├── tauri.conf.json                # macOS titleBarStyle: Overlay、Bundle Identifier、CSP
│   ├── capabilities/default.json      # Tauri 2 权限声明（dialog/clipboard/opener/window）
│   └── src/
│       ├── main.rs
│       ├── lib.rs                     # AppState 初始化、原生 macOS MenuBar、全局快捷键
│       ├── rpc.rs                     # 统一 RPC 分发层 (log.* / commit.* / branches.* / ops.* / merge.* / app.*)
│       ├── windows.rs                 # 主窗口 / 独立 Merge 窗口 / 独立 Diff 窗口生命周期与位置记忆
│       └── events.rs                  # 订阅 rebased-core 事件并 emit 到对应 WebviewWindow
└── web/                               # Vite + Preact 10 + TypeScript + CodeMirror 6
    ├── package.json
    ├── vite.config.ts                 # 多页面入口: index.html (主窗口), merge.html (三栏合并), diff.html (独立Diff)
    ├── index.html / merge.html / diff.html
    ├── public/icons/                  # 从 vs-idea-gittool/media/icons 迁入的 expui SVG 图标
    └── src/
        ├── types/generated.ts         # ts-rs 从 rebased-types 自动生成的类型定义
        ├── lib/                       # 复用并适配原 webview/lib/*
        │   ├── rpc.ts                 # Tauri invoke/listen 适配器（保持 call/send/on 契约兼容）
        │   ├── base.css               # IntelliJ New UI 样式基础 (ij-dark / ij-light)
        │   ├── components.tsx / icons.tsx / keys.ts / l10n.ts / menu.tsx / menuPlacement.ts
        ├── shell/                     # 桌面工作台外壳（全新设计）
        │   ├── App.tsx                # 顶栏 + 多仓库 Tab + Split 主布局 + Console + Modal/Toast 宿主
        │   ├── TopToolbar.tsx         # macOS Overlay 拖拽区 + 仓库切换 + Branches Popup 按钮 + Update/Commit/Push/Fetch
        │   ├── BranchesPopup.tsx      # 真正的悬浮 Branches Popup（复用 commit/branchesTab 逻辑与快捷键）
        │   ├── GitConsole.tsx         # 底部可折叠 Git 命令日志流面板
        │   ├── ModalHost.tsx          # 悬浮模态 Dialog 宿主（支持 Esc / Cmd+Enter / 焦点陷阱）
        │   ├── WelcomeView.tsx        # 空状态：打开仓库 / Clone / Init / 最近仓库列表
        │   └── SettingsModal.tsx      # 桌面应用设置面板
        ├── diff/                      # 独立 Diff & Blame 视图
        │   ├── DiffViewer.tsx         # CodeMirror 6 驱动的 Side-by-Side / Unified Diff（大文件 + 语法高亮）
        │   ├── BlameView.tsx          # 独立文件 Blame 视图（点击行联动 Log）
        │   └── main.tsx               # 独立 Diff 窗口入口
        ├── log/                       # 迁移原 webview/log/*
        ├── commit/                    # 迁移原 webview/commit/*（移除 AI Commit）
        ├── merge/                     # 迁移原 webview/merge/*（对接 rebased-merge-wasm）
        └── dialog/                    # 迁移原 webview/dialog/*（改为悬浮模态组件）
```

### 2.2 关键架构决策详解

#### 决策 A：为什么 `rebased-merge` 需要 Native + WASM 双编译？
读原版 `src/webview/merge/engine.ts` 可知，CodeMirror 6 的 `StateField.update(value, tr)` **必须是同步函数**：
- 用户在三栏合并的中间编辑器每次敲键盘，都需要同步调用 `model.onUserEdit(line1, line2, shift)` 来移动后续冲突块的行号范围；
- 同时通过 `invertedEffects` 把前后 `ChangeState[]` 绑定到 CodeMirror 原生 Undo/Redo 历史栈里。
- 如果通过 Tauri 异步 `invoke` 调后端，既无法放进 `StateField.update`，又会破坏 Undo/Redo 原子性。
- **解法**：`crates/rebased-merge` 不依赖任何 IO/tokio，编译成两部分：
  1. **Native Rust**：被 `rebased-core` 直接调用，用于后台 Conflicts 会话、`Resolve All Simple Conflicts`、单测验证。
  2. **WASM（`crates/rebased-merge-wasm`）**：被 `web/src/merge/engine.ts` 和 `web/src/diff/` 同步调用。
- **结果**：100% 单一 Rust 源码实现（零 TS 复制逻辑、零算法漂移），同时达到 60/120fps 同步编辑手感。

#### 决策 B：统一 JSON-RPC 桥接设计（最大化复用前端资产）
原 `src/webview/lib/rpc.ts` 只有 4 个核心原语：`call(method, params)`、`send(method, params)`、`on(event, cb)`、`persisted/persist`。
在 `rebased-rs` 中保留相同函数签名，仅替换底层实现：
- `call(method, params)` → `invoke('rpc', { scope, method, params })`（`scope` 标识 `app` / `log:<tabId>` / `commit` / `branches` / `merge:<sessionId>` / `dialog:<dialogId>`）。
- `on(event, cb)` → `listen('rpc:evt', payload)` 按 `scope` 与 `name` 分发。
- `persisted/persist` → `localStorage`（带 `scope` 前缀）+ 关键布局设置同步回 SQLite。
- **类型安全**：`crates/rebased-types` 使用 `ts-rs` 导出 `web/src/types/generated.ts`，前后端协议字段一处修改、编译期双端校验。

#### 决策 C：Git 引擎演进策略（先对齐语义，再按需 `gix` 提速）
- **Phase 1–4 统一走异步 `git` CLI**（复刻原 `git/exec.ts` 参数与 `-z` NUL 分隔输出）：
  - 100% 兼容用户本机的 SSH config、macOS Keychain credential helper、GPG 签名、Git hooks、worktrees、submodules、Git 2.38+ `--update-refs`、Git 2.40+ `merge-tree`。
  - 天然产出完整的 **Git Console** 命令镜像。
- **Phase 5 按性能剖析引入 `gix`（gitoxide）**：
  - 仅在已验证的性能热路径（如 10 万+ commit 仓库的图遍历、高频 blob 读取、refs 扫描）增加 `gix` 只读快路径，写操作和网络操作始终保留系统 `git` CLI。

#### 决策 D：macOS 专项工程设计
1. **Login Shell 环境继承（`env.rs`）**：macOS 从 Finder/Spotlight 启动 `.app` 时 `PATH` 只有 `/usr/bin:/bin`，找不到 Homebrew 的 `/opt/homebrew/bin/git` 或 `gpg`/`ssh-agent`。启动时异步执行一次 `$SHELL -ilc 'env -0'`（带 2s 超时兜底常见路径 `/opt/homebrew/bin:/usr/local/bin`），提取 `PATH`、`SSH_AUTH_SOCK`、`GPG_TTY`、`GNUPGHOME` 注入所有 `git` 子进程。
2. **Overlay 标题栏与交通灯避让**：`tauri.conf.json` 设置 `titleBarStyle: "Overlay"` + `hiddenTitle: true`，顶部自定义工具栏左侧留 `76px` 安全区避让红黄绿按钮，空白区加 `data-tauri-drag-region`。
3. **独立多窗口治理**：
   - 主窗口支持 `Cmd+N` 打开新工作区窗口；
   - 三栏 Merge 窗口按 `(repo_root, file_path)` 生成唯一 window label（重复打开则 `set_focus()`），记住窗口宽高与屏幕坐标；
   - 关闭拦截：`on_window_event(CloseRequested)` 在迭代冲突模式下自动触发 `Save and Close` 保存当前进度。
4. **原生菜单与 IntelliJ macOS 快捷键**：
   - `Cmd+T` Update Project、`Cmd+K` Commit、`Cmd+Shift+K` Push、`Ctrl+V` / `Cmd+Shift+\`` Branches Popup、`Cmd+Option+N` New Branch、`Cmd+9` Focus Log、`Cmd+Option+Z` Rollback、`F7` / `Shift+F7` Next/Prev Diff。

---

## 3. 原代码库精确迁移映射表

### 3.1 后端逻辑（`vs-idea-gittool/src` → Rust Crates）

| 原文件路径 | 目标 Rust 模块 | 改造说明 |
|---|---|---|
| `src/shared/types.ts`, `*Protocol.ts` | `crates/rebased-types/src/*.rs` | 用 `serde` + `ts-rs` 重写，统一 camelCase JSON |
| `src/shared/intellijDiff.ts` | `crates/rebased-merge/src/intellij_diff.rs` | 完整逐行移植 Reindexer + MyersLCS，保持 tie-breaking 一致 |
| `src/shared/lineDiff.ts` | `crates/rebased-merge/src/line_diff.rs` | 完整移植 |
| `src/shared/mergeResolve.ts` | `crates/rebased-merge/src/resolve.rs` | 移植 ByWordRt/ByCharRt/ChunkOptimizer/Magic Resolve，Unicode 脚本判断用 `unicode-general-category` / `unicode-script` |
| `src/shared/mergeModel.ts` | `crates/rebased-merge/src/model.rs` | 移植 `MergeModel`，通过 `rebased-merge-wasm` 同时服务前端 |
| `src/git/exec.ts` | `crates/rebased-core/src/exec.rs` | `tokio::process::Command` + `CancellationToken` + Console broadcast |
| `src/git/paths.ts` | `crates/rebased-core/src/repo/paths.rs` | `std::fs::canonicalize` + macOS APFS 大小写/symlink 规范化 |
| `src/git/repository.ts` | `crates/rebased-core/src/repo/*.rs` | 拆分为 `status.rs` / `refs.rs` / `watcher.rs` / `repository.rs` |
| `src/git/manager.ts` | `crates/rebased-core/src/repo/manager.rs` | 脱离 `vscode.workspaceFolders`，改为用户打开的仓库列表 + SQLite 持久化 |
| `src/git/graph.ts` | `crates/rebased-core/src/graph.rs` | 完整移植增量 `GraphLayout`、折叠与长边算法 |
| `src/git/logStream.ts` | `crates/rebased-core/src/log/stream.rs` | 流式读取 stdout chunk，逐条解析 commit |
| `src/features/log/{filters,model,details,fileDiff,inMemory,compare,logTab}.ts` | `crates/rebased-core/src/log/*.rs` | 合并为一个多 Tab `LogService`，每个 tab 独立 `LogModel` 与 `gen` 编号 |
| `src/features/log/annotate.ts` | `crates/rebased-core/src/log/blame.rs` | 改造为独立 Blame 数据服务（供 `web/src/diff/BlameView.tsx` 消费） |
| `src/features/commit/{changelists,shelf,gitOps,patchCommits,patchDialog,view}.ts` | `crates/rebased-core/src/commit/*.rs` | 完整迁移无暂存区勾选提交、Changelist、Shelf、Stash、Patch |
| `src/features/commit/{conflicts,mergeTool}.ts` | `crates/rebased-core/src/conflicts/*.rs` + `src-tauri/src/windows.rs` | 迭代式冲突控制器 + 弹出独立原生 Merge 窗口 |
| `src/features/ops/{engine,branches,branchActions,branchesTab,remote,update,history,worktrees,changes,common}.ts` | `crates/rebased-core/src/ops/*.rs` | 完整迁移全部 Git Ops；Interactive Rebase 使用本地临时 socket/helper 替代 Node IPC |
| `src/host/{webviewHost,dialog,ui,output,popOut,l10n}.ts` | `src-tauri/src/{rpc,windows,events}.rs` | 统一映射到 Tauri 2 命令、窗口与事件系统 |

### 3.2 前端界面与全部 Dialog 清单（`vs-idea-gittool/src/webview` → `web/src`）

| 模块 | 原文件清单 | 目标位置 | 改造要点 |
|---|---|---|---|
| **共享组件库** | `lib/{base.css,components.tsx,icons.tsx,keys.ts,l10n.ts,menu.tsx,menuPlacement.ts,monoIcons.ts,rpc.ts}` | `web/src/lib/` | 替换 `rpc.ts` 为 Tauri 桥接；移除 `vscode.css`；`icons.tsx` 指向 Vite 静态资源 `/icons/` |
| **Log 视图** | `log/{main,store,table,graph,refs,branches,changes,filterBar,menus,diffView,diffAlign,log.css,diffView.css}` | `web/src/log/` | 从独立页面改为可挂载多个实例的 `<LogTabView tabId={...} />`，支持 Tab 切换 |
| **Commit 视图** | `commit/{main,commitTab,commitPanel,changesTree,shelfTab,stashTab,branchesTab,diffPreview,format,commit.css}` | `web/src/commit/` | 移除 AI sparkle 按钮；`branchesTab` 升级复用到顶部悬浮 `<BranchesPopup />`；Diff Preview 接入统一 DiffViewer |
| **Merge 窗口** | `merge/{main,controller,engine,theme,merge.css}` | `web/src/merge/` | 独立 `merge.html` 窗口入口；`engine.ts` & `controller.ts` 改调 `rebased-merge-wasm` |
| **通用 Dialog** | `dialog/{frame,registry,dialog.css}`, `dialogs/confirm.tsx` | `web/src/dialog/` | 由独立页面改为 `ModalHost` 悬浮模态渲染（支持多级弹窗栈） |
| **Commit Dialogs** | `dialogs/commit/{changeDialogs,changesSelector,conflictsDialog,createPatchDialog,stashDialogs}` | `web/src/dialog/commit/` | 涵盖：Rollback、Shelve、Unshelve、Create Patch、Stash、Unstash、**Conflicts 迭代对话框** |
| **Log Dialogs** | `dialogs/log/newCommitMessage.tsx` | `web/src/dialog/log/` | 涵盖：Edit Commit Message / Reword / Squash Message |
| **Ops Dialogs** | `dialogs/ops/{push,interactiveRebase,mergeRebase,remotes,simple,worktree,widgets}` | `web/src/dialog/ops/` | 涵盖：Push、Push Rejected、Update Project、Pull、Fetch、Merge、Rebase、**Interactive Rebase**、Reset HEAD、New Branch、Create Tag、Checkout Tag/Rev、Remotes、Clone、Init、New Worktree |

---

## 4. 详细分阶段实施计划

---

### Phase 0：工程脚手架、RPC 协议骨架与 macOS 桌面外壳
**目标**：跑通编译、开发热重载、macOS 融合标题栏、系统主题同步、双向 RPC 和最基础的“打开仓库 + Git Console”。

#### 任务清单
1. **Workspace 初始化**
   - [ ] 创建根 `Cargo.toml`（成员：`rebased-types`, `rebased-merge`, `rebased-merge-wasm`, `rebased-core`, `src-tauri`）与 `package.json`（pnpm + `@tauri-apps/cli` v2）。
   - [ ] 初始化 `src-tauri/`（Tauri 2，`tauri.conf.json` 配置 `titleBarStyle: "Overlay"`、`hiddenTitle: true`、最小窗口 `1024x680`、CSP 允许 `wasm-unsafe-eval` 仅用于本地 WASM）。
   - [ ] 初始化 `web/`（Vite + Preact 10 + TypeScript + `vite-plugin-wasm` / `wasm-pack` 构建脚本）。
   - [ ] 复制 `vs-idea-gittool/media/icons/` 与 `NOTICE` 到 `web/public/icons/`，保留 `l10n/` 中英文语言包。
2. **基础核心设施（`rebased-core` + `src-tauri`）**
   - [ ] 实现 `rebased-core/src/env.rs`：macOS Login Shell 环境解析器（解析 `PATH`、`SSH_AUTH_SOCK`、`GPG_TTY`），带单测。
   - [ ] 实现 `rebased-core/src/exec.rs`：异步 `GitExecutor`，统一注入 `-c core.quotepath=false -c color.ui=false -c log.showSignature=false`、`GIT_TERMINAL_PROMPT=0`、`LC_ALL=C`，支持 `CancellationToken`、stderr 行回调、执行耗时记录，并通过 `tokio::sync::broadcast` 发送 Git Console 日志事件。
   - [ ] 实现 `rebased-core/src/store/`：SQLite 初始化与 schema migration（表：`workspaces`, `recent_repos`, `kv_settings`, `favorites`, `changelists`, `commit_history`）。
   - [ ] 实现 `src-tauri/src/rpc.rs` 与 `events.rs`：统一 `#[tauri::command] async fn rpc(scope, method, params)` 分发器与错误序列化（区分 `CancelledError` 不弹错误提示）。
   - [ ] 实现 `src-tauri/src/lib.rs`：原生 macOS MenuBar（File: Open Repository / Clone / Init / Close Tab；Edit: Undo/Redo/Copy/Paste；View: Toggle Console / Toggle Sidebar；Window）。
3. **前端外壳与基础迁移**
   - [ ] 迁移 `web/src/lib/`（`base.css`, `components.tsx`, `icons.tsx`, `keys.ts`, `l10n.ts`, `menu.tsx`, `menuPlacement.ts`），重写 `rpc.ts` 对接 Tauri `invoke`/`listen`。
   - [ ] 实现 `web/src/shell/` 骨架：`TopToolbar`（带 macOS 交通灯留白和拖拽区）、`WelcomeView`（原生目录选择器打开 Git 仓库）、可折叠 `GitConsole` 面板、`ModalHost` 容器、Toast 通知与 Progress 进度条。
   - [ ] 接入 macOS 系统深浅色监听，动态切换 `body.ij-dark` / `body.ij-light`。

#### Phase 0 验收标准（DoD）
- `cargo test --workspace` 与 `pnpm --dir web typecheck` 全绿。
- `pnpm tauri dev` 在 macOS 启动窗口，标题栏无割裂感，深浅色随系统实时切换。
- 选择任意本地 Git 仓库后，可在底部 Git Console 看到 `git rev-parse --show-toplevel` 执行记录，且重启 App 自动恢复已打开仓库。

---

### Phase 1：多仓库引擎 + Git Log Graph + 独立 Diff & Blame 闭环
**目标**：成为一个**只读层面已高度可用**的 macOS Git 历史浏览器（多仓库 Log、搜索过滤、Commit 详情、Side-by-Side/Unified Diff、File History、Blame）。

#### 任务清单
1. **仓库模型与 FSEvents 监听（`rebased-core/src/repo/`）**
   - [ ] `paths.rs`：symlink realpath 解析与仓库归属匹配（移植 `test/repoPaths.test.ts` 用例）。
   - [ ] `status.rs`：`git --no-optional-locks status --porcelain=v2 -z` 完整解析（`1`/`2`/`u`/`?`/`!`、rename `origPath`、`statusFromXY`）。
   - [ ] `refs.rs`：`for-each-ref`（local/remote/tag/peeled/ahead/behind/gone/date/favorites）、`remote -v`、`stash list` 解析。
   - [ ] `repository.rs`：状态缓存、`detect_operation()`（merge/rebase/cherry-pick/revert/bisect/am）、`batch()` 挂起与 `run_refresh()` 并发合并防抖。
   - [ ] `watcher.rs`：`notify` macOS FSEvents 监听工作区与 `.git`（过滤 `objects/`、`*.lock`、`FETCH_HEAD`、`logs/`）+ worktree `commonDir/refs` 监听 + 300ms debounce。
   - [ ] `manager.rs`：多仓库打开/关闭/嵌套扫描（`maxDepth`）、最近仓库列表、工作区管理。
2. **Commit Graph 与 Log 引擎（`rebased-core/src/graph.rs`, `log/`）**
   - [ ] 移植 `graph.rs`：增量 `GraphLayout`、`collapse()` 线性折叠、`LONG_EDGE_SIZE` 长边裁剪与跳转锚点（对照 `test/graph.test.ts` 100% 通过）。
   - [ ] `log/stream.rs`：流式 `git log` 解析（对照 `test/logStream.test.ts`）。
   - [ ] `log/filters.rs`：全部过滤条件（branches、users、me、since/until、paths、follow、lines `-L`、text/regex/matchCase、sort topo/date、firstParent、noMerges、roots）（对照 `test/logFilters.test.ts`）。
   - [ ] `log/model.rs`：分页按需加载（`getRows(start, count)`）、多仓库按提交时间归并、`gen` 代际号防旧数据污染、HEAD 可达性计算（`inCurrentBranch`）。
   - [ ] `log/details.rs`：批量/单 commit 详情、changes（含 rename/numstat）、merge commit `toParents`、`containingBranches`（"In N branches"）、GPG 签名信息、`webUrl` 解析（GitHub/GitLab/Bitbucket）。
   - [ ] `log/file_diff.rs`：生成结构化 `FileDiffResult`（支持 context lines 控制、二进制检测、大文件阈值保护）+ 原始左右文件内容读取（供 CodeMirror 6 全量 Diff 使用）。
   - [ ] `log/blame.rs`：`git blame --porcelain`（支持忽略空白、检测文件内/跨文件移动 `-M`/`-C`），返回每行 commit/author/date/summary。
   - [ ] `log/in_memory.rs`（可放 Phase 1 末尾或 Phase 3）：Git 2.40+ `merge-tree` 无工作区改写（对照 `test/logInMemory.test.ts`）。
3. **前端 Log + 独立 Diff Viewer + Blame 视图**
   - [ ] 迁移 `web/src/log/*` 并改为多 Tab 架构（支持主 Log Tab + `Option+G` 新建过滤 Tab + File History Tab + Compare Refs Tab）。
   - [ ] 实现 `web/src/diff/DiffViewer.tsx`：
     - 内嵌预览模式：复用并增强 `log/diffView.tsx`（轻量高速、Side-by-Side / Unified / 折叠未改行）。
     - 完整视图 / 独立 Diff 窗口（`diff.html`）：基于 **CodeMirror 6** 实现语法高亮（`@codemirror/language-data`）、行内 word diff（调用 `rebased-merge-wasm`）、双栏同步滚动、`F7`/`Shift+F7` 差异导航、拷贝内容/路径、在外部编辑器打开（Cursor / VS Code / Zed / Finder）。
   - [ ] 实现 `web/src/diff/BlameView.tsx`：左侧 Annotate 染色条（按时间热力图或按作者着色）+ 行内代码高亮 + 点击跳转 Log 对应 commit 或查看该次修改 Diff。

#### Phase 1 验收标准（DoD）
- 打开包含 10,000+ commits 的大型仓库，首屏 Log Graph 渲染 < 300ms，快速滚动虚拟列表无卡顿。
- 全部 Filter（Branch/User/Date/Path/Regex/Multi-root）与 Graph 选项工作正常。
- 双击任意 Commit 中的变更文件打开完整语法高亮 Diff；右键文件打开 File History 与 Blame 视图并可反查 Commit。
- 终端执行外部 `git commit` / `git checkout` 后，App 在 500ms 内通过 FSEvents 自动刷新，无重复刷新死循环。

---

### Phase 2：Commit 工作流（无暂存区勾选提交 / Changelists / Shelf / Stash / Patch）
**目标**：完整复刻 IntelliJ 最受欢迎的 Commit 面板体验，成为日常提交代码的主力工具。

#### 任务清单
1. **Rust Commit 核心引擎（`rebased-core/src/commit/`）**
   - [ ] `changelists.rs`：多 Changelist CRUD、默认 Active Changelist、文件拖放移动、勾选状态（`included` keys）持久化到 SQLite。
   - [ ] `git_ops.rs`（核心重点，对照 `test/commit.test.ts`、`test/commitGaps.test.ts`）：
     - **无暂存区精准提交**：拷贝当前 `.git/index` 到临时 `GIT_INDEX_FILE`，按勾选文件集合执行 `add`/`rm` 后提交，并精确同步回主索引，确保未勾选文件的本地修改与暂存状态均不被破坏。
     - **Amend**：支持 Amend HEAD 以及 Amend 历史 commit；处理空仓库首次提交、GPG Sign (`-S`)、Skip Hooks (`--no-verify`)、Author (`--author`)、Sign-off (`-s`)、Extra Commit for File Movements。
     - **文件级操作**：Rollback（还原修改/删除新增文件）、Add to VCS、Remove from VCS (`git rm --cached`)、Add to `.gitignore`、Delete unversioned files。
   - [ ] `shelf.rs`（对照 `test/shelf.test.ts`）：
     - 独立存储在 `~/Library/Application Support/dev.sunowind.rebased-rs/shelves/<repo-hash>/`。
     - 生成 unified patch + 存储二进制/untracked 文件原始 blob。
     - 支持 Shelve（对话框选择文件）、Shelve Silently、Unshelve（含冲突返回 `ConflictContext`）、Recently Deleted 回收站、Restore / Permanently Delete、Import Patch to Shelf。
   - [ ] `stash.rs`：Stash（message / keep-index / include-untracked）、Unstash（apply / pop / reinstate-index / checkout as new branch）、查看 Stash 影响文件与 Diff、Drop / Clear。
   - [ ] `patch.rs`：从工作区变更或指定 Commits 生成 Patch 文件 / 复制到剪贴板；支持 Reverse Patch、Rebase Paths、Apply Patch（从文件或剪贴板）。
2. **前端 Commit 面板与 Dialog 迁移**
   - [ ] 迁移 `web/src/commit/{commitTab,commitPanel,changesTree,shelfTab,stashTab,diffPreview,format,commit.css}`，彻底移除 AI Commit 相关 UI 与状态。
   - [ ] 迁移 Commit 系列 Dialog 到 `ModalHost`：
     - `Rollback Changes`、`Shelve Changes`、`Unshelve Changes`、`Create Patch`、`Stash`、`Unstash`、`New/Edit Changelist`、`Confirm`。
   - [ ] 实现 Commit 面板的 **Show Diff Preview** 联动：单击或上下箭头选中变更文件，右侧实时联动展示 DiffViewer。
   - [ ] 支持拖拽文件跨 Changelist，支持 Speed Search（在树里直接打字过滤文件）。

#### Phase 2 验收标准（DoD）
- `cargo test -p rebased-core commit` 覆盖所有原 `commit.test.ts`、`commitGaps.test.ts`、`shelf.test.ts` 场景（含中文路径、空格路径、rename、部分勾选提交、含 untracked 的 Shelve/Unshelve）。
- 在真实仓库中可流畅完成：新建 Changelist → 勾选部分文件 → 看 Diff Preview → 填写 Message（带历史回溯）→ Commit / Amend / Rollback / Shelve / Stash。

---

### Phase 3：悬浮 Branches Popup + 远程操作 + Update Project + 历史改写 & Worktrees
**目标**：补齐全部日常高频与高阶 Git 操作，实现真正的悬浮 Branches Popup 与 Interactive Rebase。

#### 任务清单
1. **Rust Ops 核心引擎（`rebased-core/src/ops/`）**
   - [ ] `engine.rs`（对照 `test/ops-engine.test.ts`、`test/ops-gaps.test.ts`）：
     - **Smart Checkout / Smart Merge**：检测脏工作区冲突，按策略自动 Stash 或 Shelve，操作完成后自动恢复；若恢复时产生冲突，封装 `ConflictContext` 交给冲突控制器。
     - **Ongoing Operation 控制**：Abort / Continue / Skip（适配 merge / rebase / cherry-pick / revert / am）。
   - [ ] `branches.rs`（对照 `test/branchActions.test.ts`）：
     - 构建 Branches 树模型（Recent / Local / Remote / Tags）、收藏星标、按目录分组、多仓库 **Synchronous Branch Control**（公共分支识别与同步切换/合并/删除）。
     - 实现全部 Branch/Tag Actions：Checkout、New Branch from、Checkout and Rebase、Checkout and Update、Compare with Current、Show Diff with Working Tree、Rebase Current onto、Merge into Current、Pull (Merge/Rebase)、Update、Push、Rename、Delete、Track Remote、Toggle Favorite。
   - [ ] `remote.rs`：
     - Push 计划计算（列出待推送 commits 与目标远程分支）、Force Push（默认 `--force-with-lease`）、Push Tags（none/all/current）、Run Git Hooks 开关、Push All up to Here。
     - **Push Rejected 对话框流**：自动检测 non-fast-forward，支持一键 Rebase / Merge 后重推，或按配置 `autoUpdateOnRejected` 自动执行。
     - Fetch（支持 `--prune`）、Pull、Remotes 管理（增删改 fetch/push URL）、Clone（带进度条与自动打开）、Init、Unshallow。
   - [ ] `update.rs`：
     - **Update Project**（Merge / Rebase / Branch Default + Clean Working Tree via Stash or Shelve + 多仓库并行/顺序执行 + 结果摘要）。
     - **Reset to Remote Branch** 与 **Update Force-Pushed Branch**。
   - [ ] `history.rs`：
     - **Interactive Rebase 编排器**：Rust 内置轻量 helper（通过设置 `GIT_SEQUENCE_EDITOR` 和 `GIT_EDITOR` 指向当前二进制的 `--rebase-editor` 子模式或临时脚本），安全执行 Pick / Reword / Edit / Squash / Fixup / Drop / Reorder，支持 `--update-refs`（Git 2.38+）与 `--autosquash`。
     - 快捷历史操作：Edit Commit Message (Reword)、Fixup、Squash Into、Squash Commits、Drop Commits、Undo Commit（保留改动并把原 commit message 回填到 Commit 框）、Revert、Cherry-Pick、Reset HEAD（Soft/Mixed/Hard/Keep）、Create Tag、Checkout Revision。
     - 接入 `log/in_memory.rs`：Drop Selected Changes、Extract Selected Changes、Add Commits to Remote Branch。
   - [ ] `worktrees.rs`：Worktree 列表、新建 Worktree（选择 branch/ref 与目录）、在**新窗口或新 Tab** 打开 Worktree、Lock / Unlock、Delete、Prune。
2. **前端 Branches Popup + Ops Dialog 迁移**
   - [ ] 实现 `web/src/shell/BranchesPopup.tsx`：点击顶部工具栏当前分支或按快捷键 `Ctrl+V` / `Cmd+Shift+\`` 弹出真正的悬浮层，完整支持“Search for branches and actions”高亮、方向键进入右侧子菜单、双击 Checkout、收藏星标、Ongoing Operation 顶部操作条。
   - [ ] 迁移全部 Ops Dialog（`push`, `pushRejected`, `updateProject`, `pull`, `fetch`, `merge`, `rebase`, `interactiveRebase`, `resetHead`, `newBranch`, `createTag`, `checkoutRef`, `remotes`, `clone`, `worktree`, `newCommitMessage`）。
   - [ ] 左侧侧边栏补齐 Worktrees 面板与 Commit / Shelf / Stash 切换。

#### Phase 3 验收标准（DoD）
- `cargo test -p rebased-core ops` 覆盖原 `ops-engine.test.ts`、`ops-gaps.test.ts`、`branchActions.test.ts` 全部用例。
- 在真实仓库完成端到端流程：Interactive Rebase（重排 + Squash + Reword + Drop）→ Push（模拟 Rejected 后一键 Rebase 重推）→ Update Project（带脏工作区自动 Shelve/Unshelve）→ 多仓库同步建分支/切分支 → 创建并打开 Worktree。

---

### Phase 4：全 Rust 三栏 Merge 算法（Native + WASM）+ Conflicts 迭代会话 + 独立 Merge 窗口
**目标**：将 IdeaGitTool 最核心的护城河——IntelliJ 三栏合并体验——完整以纯 Rust 算法 + 独立原生 macOS 窗口落地。

#### 任务清单
1. **纯 Rust Diff/Merge 算法库（`crates/rebased-merge`）**
   - [ ] `intellij_diff.rs`：移植 `Reindexer` + `MyersLCS`（249 行），确保与 IntelliJ `Diff.buildChanges` 的等长 LCS tie-breaking 完全一致。
   - [ ] `line_diff.rs`：移植 `src/shared/lineDiff.ts`（对照 `test/lineDiff.test.ts`）。
   - [ ] `resolve.rs`：移植 `src/shared/mergeResolve.ts`（726 行：`ByWordRt`、`ByCharRt`、`ChunkOptimizer`、`ComparisonMergeUtil`、`TrimUtil`、CJK/连续脚本分词、`try_resolve` Magic Resolve、`inner_differences`）（对照 `test/mergeResolve.test.ts` 全量黄金用例）。
   - [ ] `model.rs`：移植 `src/shared/mergeModel.ts`（488 行：`MergeModel::create`、`IgnorePolicy`、`split_text`/`join_text` CRLF 保留、`on_user_edit`、`apply`/`append`/`ignore`/`resolve_auto`/`accept_side`、`take_edits`）（对照 `test/mergeModel.test.ts` 全量黄金用例）。
   - [ ] 构建 `crates/rebased-merge-wasm`：通过 `wasm-bindgen` 导出同步 API：
     - `create_merge_model(base, left, right, ignore_policy)`
     - `apply_user_edits(changes_json, states_json, edits_json) -> states_json`
     - `run_merge_command(snapshot_json, cmd_json) -> { edits, states, content_modified }`
     - `compute_inner_differences(base, left, right, ignore_policy)`
     - `compute_word_diff(left, right)`（同时给 Phase 1 的 DiffViewer 使用！）
2. **Rust 冲突解决会话控制器（`rebased-core/src/conflicts/`）**
   - [ ] `session.rs`（复刻 `MergeConflictIterativeDataHolder`）：
     - 为当前冲突对话框维护每文件的 `MergeModel` 状态与 `MergeProgress`（支持半合并文件 `Save and Close` 后重新打开续接）。
     - 区分普通文本冲突 vs 二进制/删除-修改冲突（仅提供 Accept Left / Accept Right）。
     - `Resolve All Simple Conflicts`：在 Rust 后台并行对所有未解决文件跑 `rebased_merge` 自动消解，实时汇总已解决数。
     - `Accept and Finish`：恢复 CRLF 与尾行规范，写回工作区文件并 `git add` 标记已解决；若全部冲突清零，自动完成 merge commit 或 `git rebase --continue` / `cherry-pick --continue`。
     - 支持 `ConflictContext`（Smart Merge / Smart Checkout / Update 恢复 Stash/Shelf 产生的冲突，正确展示来源标题且保留原 stash/shelf）。
   - [ ] `src-tauri/src/windows.rs`：为每个待合并文件打开独立原生 `WebviewWindow`（`merge.html?session=<id>&file=<encoded>`），支持记住窗口几何大小与关闭拦截（自动发送 `Save and Close` 进度）。
3. **前端 Conflicts Dialog & 三栏 Merge 窗口迁移**
   - [ ] 迁移 `web/src/dialog/commit/conflictsDialog.tsx`（Unresolved / Resolved 分组、`resolved/total` 徽标、内联 Accept 按钮、Group by directory、Resolve All Simple Conflicts）。
   - [ ] 迁移 `web/src/merge/{main,controller,engine,theme,merge.css}` 到独立入口 `merge.html`：
     - 替换原 TS `MergeModel`/`innerDifferences` 引用为 `rebased-merge-wasm` 同步调用。
     - 完整保留：三栏 CodeMirror 6（左 Yours 镜像 gutter、中可编辑 Result、右 Theirs）、SVG 曲线连接器（已解决变虚线）、同步滚动、词级高亮、Gutter `»`/`«`/`×`/Magic 按钮（`Cmd+Click` 整块解决）、Undo/Redo 同步回滚 `ChangeState`、折叠未改行（`contextLines` 1/2/4/8/-1）、`Compare Contents`（弹出独立 Diff 窗口）、`F7`/`Shift+F7` 导航。

#### Phase 4 验收标准（DoD）
- `cargo test -p rebased-merge` 通过从 `vs-idea-gittool/test/{mergeModel,mergeResolve,lineDiff}.test.ts` 逐条迁移的全部黄金单元测试（100% 行为等价）。
- 在真实仓库制造复杂 3-way 文本冲突 + 简单可自动合并冲突 + 二进制冲突 + 删除/修改冲突 + Rebase 冲突 + Smart Checkout Stash 冲突，全链路在独立 Merge 窗口解决并自动完成提交/继续 Rebase，无数据丢失、CRLF 与尾换行保持原样。

---

### Phase 5：macOS 原生打磨、CLI、性能优化与分发打包
**目标**：从“能用”打磨到“每天愿意常驻 Dock 的 macOS 精品原生工具”。

#### 任务清单
1. **macOS 原生集成与 CLI**
   - [ ] 完整 macOS 快捷键体系（IntelliJ macOS 键位 + 可自定义开关）与原生菜单状态同步（如无冲突时禁用 Resolve Conflicts）。
   - [ ] `crates/rebased-cli` + 单实例 IPC（Unix Domain Socket / `tauri-plugin-single-instance`）：终端执行 `rebased .` 或 `rebased /path/to/repo` 直接唤起并切到该仓库；应用内支持“Install `rebased` command in PATH”。
   - [ ] 外部联动菜单：Open in Finder、Open in Terminal（支持 Ghostty / iTerm2 / Terminal.app / WezTerm）、Open in Editor（VS Code / Cursor / Zed / IntelliJ）、Open on GitHub/GitLab。
   - [ ] 窗口状态持久化：记住主窗口、Merge 窗口、Diff 窗口的位置、大小、Splitter 宽度与活跃 Tab。
2. **大仓库性能剖析与 `gix` 热路径加速**
   - [ ] 针对 50k+ commits 仓库做基准测试（Log 首屏、Graph 布局、Status 刷新、Diff 计算）。
   - [ ] 评估并将高频只读路径（`for-each-ref` / blob 读取 / 可达性计算）按需切换至 `gix`（gitoxide），降低子进程 spawn 抖动。
   - [ ] 前端虚拟列表与 SVG Graph 渲染优化（Canvas/SVG 基准对比、零不必要重排）。
3. **打包与发布**
   - [ ] 制作 macOS 应用图标（`.icns`）与 DMG 背景布局。
   - [ ] 配置 `pnpm tauri build --target aarch64-apple-darwin`（及可选 Universal Binary）产出 `.app` / `.dmg`。
   - [ ] 编写本地 smoke & 回归检查脚本（cargo test + wasm build + web typecheck + tauri build）。

#### Phase 5 验收标准（DoD）
- 冷启动到主界面可交互 < 400ms，空闲内存占用 < 120MB（远低于 JVM 版 Rebased）。
- 可打包生成可直接拖入 `/Applications` 运行的 macOS `.dmg`，脱离终端直接双击启动可正常使用 SSH/GPG/Homebrew Git。

---

### Phase 6（Post-MVP 可选扩展）
- **Local History**：基于 FSEvents + 内容寻址 blob store 的可选开关功能（默认关闭或按仓库启用）。
- **跨平台适配**：补齐 Windows (WebView2 + ConPTY/env) 与 Linux (WebKitGTK) 构建配置。
- **GitHub / GitLab PR 基础集成**：查看当前分支关联 PR 状态与快捷跳转。

---

## 5. 测试与等价性验证策略

| 测试层级 | 工具与方式 | 覆盖重点 |
|---|---|---|
| **算法黄金等价测试** | `cargo test -p rebased-merge` | 1:1 移植 `vs-idea-gittool/test/{lineDiff,mergeModel,mergeResolve}.test.ts` 全部用例，确保 MyersLCS、ByWord、Magic Resolve、onUserEdit 与原版零差异 |
| **WASM 桥接测试** | `wasm-pack test --headless` / Vitest | 验证 JS ↔ WASM 序列化、Unicode/Emoji/UTF-16 偏移与 CodeMirror 6 Undo/Redo 联动 |
| **Git 引擎真实集成测试** | `cargo test -p rebased-core` (`tempfile::TempDir`) | 移植 `graph`, `logStream`, `logFilters`, `logInMemory`, `commit`, `commitGaps`, `shelf`, `ops-engine`, `ops-gaps`, `branchActions`, `repoPaths` 测试，全部运行真实 `git` 仓库 |
| **前端组件与布局验证** | Vitest + Playwright (Mock RPC) | 借鉴原 `test/fixtures/*.mjs`，对 Log/Commit/Merge/Dialogs 在暗色/亮色下做交互与截图回归 |

---

## 6. 关键技术风险与规避方案

| 风险点 | 潜在后果 | 规避策略 |
|---|---|---|
| **macOS `.app` 启动丢失环境变量** | 双击打开后找不到 `git`/`gpg`/SSH Agent，Push/Commit 失败 | Phase 0 即实现 `env.rs` 主动读取 login shell 环境 + 常见路径兜底，并在 Settings 提供手动指定 `gitPath` |
| **FSEvents 刷新风暴** | `git status` 写 index 或编译产物变动触发无限刷新循环 | 严格使用 `--no-optional-locks`；过滤 `.git/objects`、`*.lock`、`logs/`；`batch()` 挂起 + 300ms debounce + 忽略 `.gitignore` 高频目录 |
| **无暂存区勾选提交边界** | 临时 index 同步出错导致用户工作区/暂存区状态异常 | 完整移植原 `gitOps.ts` 经过验证的临时 `GIT_INDEX_FILE` 流程，并写满边界集成测试（部分勾选、rename、delete、空仓库、冲突状态） |
| **Interactive Rebase 进程交互** | `git rebase -i` 需要外部编辑器修改 todo 文件，GUI 易卡死 | 使用 Rust 二进制内建 `--rebase-editor` 轻量模式（或一次性 JSON 文件协议），由环境变量传回预设 todo 与 reword message，零交互终端挂起 |
| **UTF-8 (Rust) vs UTF-16 (CodeMirror) 索引差异** | 含中文/Emoji 的代码在词级高亮或 `onUserEdit` 时偏移错位 | `rebased-merge` 行级区间用 0-based 行号（无编码歧义），行内字符偏移在 `rebased-merge-wasm` 出口显式转换为 UTF-16 code units，并在单测中加入 CJK + Emoji 专项用例 |
| **许可证合规** | 复用 `media/icons/` 与算法移植的开源声明遗漏 | 仓库根目录保留 `Apache-2.0` `LICENSE` 与原 `NOTICE`（注明 IntelliJ Platform 图标与 `vs-idea-gittool` 来源） |

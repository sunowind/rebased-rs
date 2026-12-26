---
name: tauri-ipc
description: 在 Rebased-rs 开发或排查 Tauri v2 命令、事件、DTO、RPC 错误及 TypeScript 绑定漂移。纯界面布局或打包问题无需使用。
---

# Rebased IPC

先读根目录 [AGENTS.md](../../../AGENTS.md)。选相邻的一个命令或事件，按调用路径定位问题。

1. 从 `web/src/lib/rpc.ts` 的 `commands` 或 `events` 跟到生成的签名，再查 `src-tauri/src/lib.rs` 的 `specta_builder()` 和 `src-tauri/src/handlers/`。优先复用适配器，保留浏览器预览和取消行为。
2. 共享 DTO 放在 `crates/rebased-types`。核对 serde 字段名、空值与缺省值。当前生成器将大整数映射为 JS number，涉及精确 ID 时验证安全整数边界。
3. 在同一个 builder 注册命令或事件。事件同时检查发出位置、目标窗口、前端订阅和关闭时的解绑。涉及插件权限或资源加载时，对照 `src-tauri/capabilities/*.json`、`src-tauri/gen/schemas/acl-manifests.json`（警惕 `*:default` 实为空集，如 `clipboard-manager:default`）与 `src-tauri/tauri.conf.json` CSP（如 `blob:`）按窗口标签最小化授权，并补静态测试防退化。
4. 错误沿 `src-tauri/src/rpc.rs` 的 RpcError 和前端适配器传递。用成功和失败或取消各一个用例验证可观察结果，尤其检查取消后是否仍然写入磁盘。

契约变化后运行 `pnpm gen-types`，检查生成差异，禁止手改 bindings.ts。最终 workspace 测试前 unset REBASED_TYPES_WRITE，该测试已覆盖漂移检查。仅做定向验证时可用 `pnpm gen-types --check`。按根目录约定完成对应门禁，涉及前端或窗口行为时使用 [ui-verify](../ui-verify/SKILL.md)。

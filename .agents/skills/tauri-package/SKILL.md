---
name: tauri-package
description: 在 Rebased-rs 构建、计时或诊断 Apple Silicon 的 Tauri v2 应用、DMG、签名、WASM 构建和标签发布检查。日常热更新和 IPC 开发无需使用。
---

# Rebased macOS 打包

从仓库根目录执行。按 [README](../../../README.zh-CN.md) 核对工具和两份锁文件对应的依赖。先检查 `python3 --version`，版本校验脚本使用 Python 3.11+ 的 tomllib。不要并行运行共享 target 的 Cargo、wasm-pack 或 Tauri 构建。

- 仅验证前端用 `pnpm --dir web build`，检查 web/dist 下的 main 入口 index.html、diff.html、merge.html 和 WASM。
- 本地验证应用用 `pnpm build:app`，然后运行 `codesign --verify --deep --strict target/aarch64-apple-darwin/release/bundle/macos/Rebased.app`。检查主程序架构和 Resources 下的许可证。
- 验证分发包用 `pnpm build`，然后运行 `bash scripts/verify-dmg.sh "$(node -p "require('./package.json').version")"`。检查挂载、签名、版本、架构、资源、编辑器冒烟测试和 SHA-256。只对本次构建成功的产物下结论。

打包脚本会生成许可清单、设置签名及路径映射，Tauri 的 beforeBuildCommand 会构建 WASM 和 Vite。直接打包即可，避免先单独构建前端。默认临时签名不能证明已公证。

定位慢构建时分开记录 WASM、Vite、Rust 和制镜时间。比较相同输入和缓存状态，注明是否包含 DMG。勿为计时清理用户缓存。若标签卡住，核对 main 上相同 SHA 的 Checks 和 scripts/wait-for-release-checks.sh 的筛选条件。保留校验，仅在明确授权时推送标签或发布。

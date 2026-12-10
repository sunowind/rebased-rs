# Rebased-rs

English | [简体中文](./README.zh-CN.md)

A lightweight, native macOS desktop Git client with an **IntelliJ / Rebased** workflow, built with **Tauri 2 + Rust + Preact + CodeMirror 6**.

> Inspired by and built upon the workflow design of [`vs-idea-gittool`](https://github.com/PGshen/vs-idea-gittool) (Apache-2.0), which itself recreates the Git UX of [Rebased](https://github.com/detachhead/rebased) and the [IntelliJ Platform](https://github.com/JetBrains/intellij-community).

## Features

- **Pure Rust Git Engine (`rebased-core`)**: Async Git execution with live Git Console mirror, FSEvents-based repository watching, multi-repo state cache, incremental Commit Graph layout with long-edge pruning, and worktree-free history rewrites (Git 2.40+).
- **Unified Rust / WASM 3-Way Merge (`rebased-merge`)**: Single Rust implementation of MyersLCS, `MergeModel`, and ByWord / Magic Resolve compiled to both native and WebAssembly, powering a zero-latency standalone 3-way merge window.
- **IntelliJ Git Workflow**:
  - Staging-free checkbox commits, **Changelists**, **Shelf** (including untracked files), and **Stash**
  - Floating **Branches Popup**, **Interactive Rebase**, **Update Project** (Smart Stash / Shelve), **Worktrees**, **File History**, and **Annotate / Blame**
  - Commit identity (`user.name <email>` & signing) preview and hook failure diagnostics with one-click `--no-verify` retry
- **Keyboard-First & macOS Native**:
  - Global **Command Palette** (`Cmd+Shift+P` / `Cmd+P`) for switching repos, branches, actions, views, themes, and locales
  - macOS Overlay titlebar, native menu bar, IntelliJ macOS keymap, login shell `PATH`/env inheritance, and `rebased` CLI launcher
  - External tool integration (**Open In…** Cursor, VS Code, Zed, Ghostty, iTerm2, Terminal, Finder, or remote browser)

## Project Status

Rebased-rs is actively used as a daily-driver macOS Git client and is currently in **maintenance & polish mode** (core workflows and UI are complete; new features are added on demand).

- **Platform**: macOS-first (built and tested on macOS).

## Architecture

```text
rebased-rs/
├── crates/
│   ├── rebased-core/        # Async Git engine, FSEvents watcher, commit graph, SQLite state
│   ├── rebased-merge/       # Pure Rust diff & 3-way merge algorithms (MyersLCS, Magic Resolve)
│   ├── rebased-merge-wasm/  # wasm-bindgen bridge compiling rebased-merge to WebAssembly
│   └── rebased-types/       # Shared serde + specta DTOs (tauri-specta -> web/src/types/bindings.ts)
├── src-tauri/               # Tauri 2 desktop shell, native menus, multi-window management
├── web/                     # Preact + TypeScript + CodeMirror 6 frontend
└── scripts/                 # WASM build, bindings.ts generation, l10n checks, CLI launcher
```

## Download & Install

Prebuilt macOS `.dmg` packages (Apple Silicon) are published on [GitHub Releases](https://github.com/sunowind/rebased-rs/releases).

> **macOS Gatekeeper note**: Releases are currently unsigned (not Apple-notarized). If macOS warns that `Rebased.app` is damaged or cannot be verified on first launch, drag it to `/Applications` and run:
> ```bash
> xattr -cr /Applications/Rebased.app
> ```

## Building from Source

### Prerequisites

- **macOS** (Apple Silicon or Intel)
- **Rust** toolchain (`rustup`) with the WASM target:
  ```bash
  rustup target add wasm32-unknown-unknown
  ```
- **`wasm-pack`**:
  ```bash
  brew install wasm-pack
  # or: cargo install wasm-pack
  ```
- **Node.js** & **pnpm** (see `mise.toml` for the recommended pnpm version)
- **Git** (Git **2.40+** recommended for full history rewrite support)

### Setup & Run

```bash
# Install workspace & frontend dependencies
pnpm install
pnpm --dir web install

# Start in development mode (builds WASM dev bundle + Vite + Tauri)
pnpm dev

# Build production macOS .app / .dmg bundle
pnpm build
```

### Verification Commands

`pnpm install` installs Husky hooks: commits run type and localization checks;
pushes run the bindings drift check, UI runner/fixture tests, and the full test
suite. The GitHub Checks workflow runs manually from the Actions tab and also
builds WASM in a clean environment.

```bash
pnpm test        # Run Rust workspace tests + frontend Vitest suite
pnpm typecheck   # TypeScript type-check (web)
pnpm gen-types   # Regenerate web/src/types/bindings.ts (tauri-specta export)
pnpm l10n-check  # Verify localization keys
```

### Optional: Install the `rebased` CLI Launcher

```bash
bash scripts/install-cli.sh
# Installs a symlink to ~/.local/bin/rebased (or pass a custom target directory)
```

## Acknowledgements & Credits

Rebased-rs would not exist without the following projects:

- **[`vs-idea-gittool`](https://github.com/PGshen/vs-idea-gittool)** (Apache-2.0) — Primary reference implementation for the IntelliJ Git UI, interaction flows, and 3-way merge behavior.
- **[Rebased](https://github.com/detachhead/rebased)** — Standalone IntelliJ-based Git client that inspired the workflow.
- **[IntelliJ Platform](https://github.com/JetBrains/intellij-community)** (Apache-2.0) — Source of the `expui` icons in `web/public/icons/` and UI terminology (`GitBundle` / `VcsBundle`).

## License

Licensed under the [Apache License, Version 2.0](./LICENSE).

See [NOTICE](./NOTICE) for required third-party attributions (including JetBrains `expui` icons and upstream notices).

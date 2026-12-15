# Rebased-rs

[![Checks](https://github.com/sunowind/rebased-rs/actions/workflows/checks.yml/badge.svg)](https://github.com/sunowind/rebased-rs/actions/workflows/checks.yml)
[![Release](https://img.shields.io/github/v/release/sunowind/rebased-rs)](https://github.com/sunowind/rebased-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE) · [简体中文](README.zh-CN.md)

A standalone macOS Git client inspired by IntelliJ IDEA’s Git tools. Review diffs, commit selected files and explore branch history without opening an IDE.

**[Download the latest release (Apple Silicon)](https://github.com/sunowind/rebased-rs/releases/latest)**

![Rebased showing a selected change, branch graph and commit details in a sample repository](.github/assets/rebased.png)

## Everyday workflows

- **Review changes.** Follow branches in the commit graph, open diffs in tabs, and inspect file history or blame.
- **Commit what you mean to.** Select files, organize changelists, and set aside unfinished edits with Shelf or Git stash.
- **Manage branches and resolve conflicts.** Switch worktrees, update a branch, push tags, edit an interactive rebase, and resolve conflicts in a three-way editor.

Press **⌘P** to browse files or **⇧⌘P** to find actions.

## Download and install

Official support is for Apple Silicon macOS. If a release includes a Windows x64 installer, it is unsigned and experimental; packaging alone does not verify installation or runtime. No Intel macOS or Linux binaries are provided.

1. Install Git if needed (`xcode-select --install`). Git 2.40+ is recommended for history editing.
2. Download the Apple Silicon DMG and its `.sha256` file from the [latest stable release](https://github.com/sunowind/rebased-rs/releases/latest). Save both files in the same directory, replace `VERSION` with the downloaded version, and run:

   ```sh
   shasum -a 256 -c Rebased_VERSION_aarch64.dmg.sha256
   ```

3. Open the DMG and drag Rebased into Applications.

**First launch:** Builds use **ad-hoc signing**, not Developer ID signing or Apple notarization. Gatekeeper may block the first launch. If you trust the download and have checked it, follow [Apple’s Open Anyway instructions](https://support.apple.com/en-us/102445) in System Settings → Privacy & Security. Stop if the checksum fails or macOS reports malware.

## FAQ

<details>
<summary>Why won’t Rebased open the three-way editor for this conflict?</summary>

During an ordinary Git merge, Rebased does not open a stage-derived result over worktree text it cannot verify (for example, an external edit or a Git merge without an `AUTO_MERGE` snapshot). Your file stays unchanged. Finish editing it externally, stage only that file, then choose **Continue Merge**.

</details>

## Project status

Rebased-rs is a personal macOS Git client used as a daily driver. The project is in **maintenance mode**. New features follow actual usage needs, with no guaranteed release schedule.

## Develop on macOS

Install Xcode Command Line Tools, stable Rust via rustup, Python 3.11+, wasm-pack and the Node.js and pnpm versions in [mise.toml](mise.toml).

```sh
rustup toolchain install --no-self-update
pnpm install --frozen-lockfile
pnpm --dir web install --frozen-lockfile --ignore-scripts
pnpm dev
```

<details>
<summary>Run local checks</summary>

Running `pnpm install` at the repository root enables Husky. Build WASM before the first type check. Before each commit, Husky checks Rust formatting, TypeScript and translations across the working tree. Unstaged changes can block a commit. The hook leaves files and staging untouched. Pushing runs no local checks.

The [Checks workflow](.github/workflows/checks.yml) runs on code pushes and pull requests to main and on manual dispatch. It builds the production web app, checks formatting, lint and binding drift, and runs both Python harness tests and the full Rust and frontend test suites. The Python harness tests do not launch the app; see the [desktop test guide](tests/ui/README.md) for native verification. Tag builds run Vite through Tauri when packaging the DMG. Run the checks locally with the following commands.

```sh
cargo fmt --all -- --check
pnpm --dir web format:check
pnpm --dir web lint
pnpm --dir web build:wasm
pnpm --dir web exec vite build
pnpm typecheck
pnpm l10n-check
python3 scripts/test_ui_fixture.py && python3 scripts/test_ui_runner.py
unset REBASED_TYPES_WRITE
cargo test --locked --workspace  # includes the binding drift check
pnpm --dir web test
cargo clippy --locked --workspace --all-targets
git diff --exit-code -- Cargo.lock pnpm-lock.yaml web/pnpm-lock.yaml
```

</details>

<details>
<summary>Build the DMG or install the CLI launcher</summary>

Run `pnpm build` to create the ARM64 DMG in `target/aarch64-apple-darwin/release/bundle/dmg/`. Verify the current DMG and generate its checksum with:

```sh
bash scripts/verify-dmg.sh "$(node -p "require('./package.json').version")"
```

The verification copies the app to a temporary location and checks the signature and architecture without launching the GUI. Optionally run `bash scripts/install-cli.sh` to install the `rebased .` launcher.

Version tags trigger a verified **draft** release. Packaging waits for Checks to pass on the exact tagged commit on main instead of rerunning the test suites. If path filters skip Checks, run Checks manually on main while it still points to that commit. Review the installation and core Git workflows before publishing. To verify Windows packaging without a release, manually run the Release workflow on main. It uploads the Windows installer as an Actions artifact only.

</details>

<details>
<summary>Architecture and generated bindings</summary>

The Tauri 2 shell hosts a Preact, TypeScript and CodeMirror interface. Rust runs Git, watches repositories and stores local state. The native and WebAssembly editors share the Rust merge engine. Run `pnpm gen-types` after changing Rust commands, events or shared types.

</details>

## Credits and license

[IdeaGitTool](https://github.com/PGshen/vs-idea-gittool) contributed the workflow, adapted UI code and merge algorithms. [Rebased](https://github.com/DetachHead/rebased) inspired the standalone client. The [IntelliJ Platform](https://github.com/JetBrains/intellij-community) supplied expui icons and terminology from GitBundle and VcsBundle.

[Apache-2.0](LICENSE) · [Upstream notices](NOTICE). Packaged builds include dependency licenses in `Rebased.app/Contents/Resources/THIRD-PARTY.txt`.

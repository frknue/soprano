# Soprano

Tiling terminal multiplexer for AI coding agents on macOS, Linux, and Windows: a Rust
workspace with a GPUI interface in Herdr's look (`gpui-pre` + `gpui-component`) and terminals
powered by Ghostty's `libghostty-vt` (`ghostty` submodule, built by `crates/ghostty-sys` with
Zig 0.16).

## Commands

```bash
cargo build                                     # debug build (com.soprano.dev identity)
cargo test                                      # whole workspace
cargo test -p soprano-model closing             # one crate, filtered
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
./scripts/dev.sh [--build-only]                 # macOS: build + launch Soprano Dev.app
./scripts/install.sh                            # macOS: release build → /Applications/Soprano.app
./scripts/install-linux.sh                      # Linux: release build → ~/.local
./scripts/ios.sh test|build|sim|device          # iPhone app in ios/ (see ios/AGENTS.md)
```

Cross-check cfg'd code from macOS with
`cargo clippy --target x86_64-unknown-linux-gnu|x86_64-pc-windows-msvc -p <crate>` (crates
with C dependencies need `zig cc` wrappers as `CC_<target>` / `AR_<target>`).

## Build and verification

- Verify changes with `cargo build` and affected crates' tests; run full workspace tests
  before handing off. Never launch the app during automated verification — panes run the
  user's shell startup files and can trigger OS permission prompts.
- Visual QA: prefer standalone demo binaries (`chat_demo`, `settings_demo`, `dashboard_demo`,
  `statistics_demo`) via `cargo run -p <crate> --example <name> -- --snapshot /abs/dir`.
- Full-app Dev bundle: run `./scripts/dev.sh` only when the user asks to launch it (use
  `--build-only` to test the bundle itself). Dev builds enable `--features visual-snapshot`
  (never release/install builds): `SOPRANO_SOCKET=<socket> <Dev binary> debug-snapshot
  [--agents] /abs/out.png` draws a fresh PNG even while hidden, and
  `debug-keys|debug-modifiers|debug-type|debug-click|debug-move|debug-scroll [--agents]`
  inject input.
- Final step: after completing and verifying any task that changes the app or its packaging,
  run `./scripts/install.sh` unless the user asks not to. This is pre-authorized: it replaces
  `/Applications/Soprano.app` and never stops or launches a running instance. Never use `sudo`
  (report permission errors instead). Skip installation for docs-only or read-only tasks.

## GitHub workflow and changelog

- `main` stays releasable. Use short-lived branches (`feat/`, `fix/`, `docs/`, `chore/`,
  `refactor/`) and preserve any existing branch or dirty worktree changes. Squash-merge and
  delete the branch only after `.github/workflows/ci.yml` (fmt, clippy, tests on all three
  OSes, `bash -n scripts/*.sh`) passes; the PR title becomes the commit subject. Mutate
  GitHub (commit, push, PR, merge, tag) only when explicitly asked:
  `git push -u origin HEAD && gh pr create --fill && gh pr merge --auto --squash --delete-branch`.
- `CHANGELOG.md` (Keep a Changelog / SemVer): after any user-visible change, add one
  user-facing line under `## [Unreleased]` in its group (`Added`, `Changed`, `Deprecated`,
  `Removed`, `Fixed`, `Security`, in that order), naming any keybinding, CLI subcommand, or
  setting. Skip for refactors, tests, and internal docs; never add a version heading during
  feature work. Keep `README.md` in sync for keybindings, CLI subcommands, or packaging.
- Cutting a release: follow `docs/RELEASING.md` (single version in root `Cargo.toml`,
  checked against `CHANGELOG.md` by `soprano-config` tests).

## Architecture

Crates under `crates/` split into headless non-UI crates (no `gpui` dependency; test without
an app) and GPUI UI crates built on `soprano-ui`. Key non-obvious boundaries:

- `soprano-platform` (OS abstractions, app identity, paths, `StateStore` for persisted app
  state) vs `soprano-config` (`settings.json` via `ConfigStore`, comment-preserving `jsonc`,
  default keybindings, automations, cron).
- `soprano-model`: `Workspace` (sessions → logical windows → layout tabs → split panes → pane
  tabs; `SplitNode` owns all geometry), drained change log, two-phase closes, persistence.
- `soprano-keys` (prefix chords, pane hints, passthrough) and `soprano-ipc` (CLI subcommands
  and the app's local socket).
- `soprano-launch` (agent/shell command lines, hooks, env, SSH+tmux remote panes in `remote/`,
  and the editable shared agent library in `setup/`), `soprano-term` (`libghostty-vt` + PTY +
  OSC 7501), `soprano-notify` (agent lifecycle → status and OS banners).
- `soprano-agents` (transcripts, timelines, turn models, dashboard grouping, omp usage
  history), `soprano-chat` (multi-protocol chat backend: ACP for `omp`/`opencode`/`agy`/
  `hermes`, Codex `app-server`, Claude `stream-json`, plus cross-agent handoff),
  `soprano-accounts` (multi-account switching and usage tracking for Claude Code, Codex CLI,
  and Antigravity).
- `soprano-mobile` (embedded Tailscale-served API + PWA in `crates/soprano-mobile/pwa`),
  paired with the native iPhone app in `ios/` (see `ios/AGENTS.md`; mobile protocol changes
  must update both clients and `SopranoKit/Tests` fixtures).
- `soprano` (bin): `main.rs` runs `soprano_ipc::cli::run_cli` first (the binary doubles as
  `$SOPRANO_BIN`), then starts the GPUI shell. The Agent Dashboard lives in a second OS
  window (`agents_window.rs`) whose keys bypass the keybinding resolver.

Voice input: `native/dictation` is a Swift helper (Apple's on-device speech, macOS 26+) built by
`scripts/build-dictation.sh` into `Contents/MacOS/SopranoDictation`; `soprano-chat-ui`'s
`dictation.rs` runs one process per recording. Test it with `SopranoDictation transcribe <file>`
(`record` opens the microphone). `cargo run` has no microphone button unless
`SOPRANO_DICTATION_HELPER` names a built helper.

Packaged assets: `resources/` (agent hooks, OpenCode/omp plugins, zsh integration, `bin/omp`,
fonts, icons) and `web/` (Next.js standalone `omp web` app built by `scripts/build-web.sh`)
ship in every release package.

## Adding a user-facing setting

`settings.json` is the source of truth. Add the optional key to `SopranoConfig`, apply it in
`resolved()` reporting bad values as a `ConfigIssue` (a typo never stops the app), document
it in the config template, write it from Settings via `ConfigStore::write`, and re-apply it
where the shell handles config changes. App state (window geometry, sidebar widths, saved
workspaces) belongs in `StateStore`, not `settings.json`.

## Conventions

- **UI look**: before building or restyling any GPUI view, read `docs/rust-rewrite/HERDR-UI.md`.
  Use `cx.soprano_theme()` tokens, its zoom helper, and `soprano-ui` fonts/icons. No
  uppercase eyebrows or status words (sections are `"Title N ⌄"`; agent status uses status
  pills). The Agent Dashboard is the one layout exception (inbox, 52 px header, chat lane,
  floating composer) using the same tokens, fonts, and icons.
- **Shortcuts**: written with macOS keys; on Linux/Windows `cmd` → Ctrl+Shift, `cmd+shift` →
  Ctrl+Shift+Alt, `ctrl+cmd` → Ctrl+Alt, plain `ctrl` stays Ctrl (`soprano-keys` matches,
  `soprano-config` displays).
- **OS isolation**: put platform differences in one small module per concern (see
  `soprano-platform`), not `#[cfg]` scattered through shared code.
- **State & tests**: stateful types take a `StateStore` (`StateStore::in_memory()` in tests)
  under `soprano-*` keys. Use sentence-style test names
  (`fn closing_the_last_pane_of_a_tab_closes_the_tab()`); test GPUI views with
  `TestAppContext`; tests must never spawn the user's real shell or touch the real keychain,
  home, or settings.
- **Shell scripts**: validate env-provided directories as absolute paths other than `/` (CI
  checks all `scripts/*.sh` with `bash -n`).

## Gotchas

- **New crate**: root `Cargo.toml` uses `members = ["crates/*"]`, so an incomplete crate dir
  breaks every cargo command workspace-wide — create `src/lib.rs` before `Cargo.toml`, and
  never reference missing path deps or `[[example]]` files.
- **Ghostty / Zig**: `crates/ghostty-sys` requires Zig 0.16 (`brew install zig@0.16` or set
  `ZIG`). Codeberg's archive endpoint for `translate_c` hangs, so run
  `./scripts/prefetch-zig-deps.sh` once per `ghostty/` pin (`dev.sh`, `install.sh`, and CI
  run it automatically). When updating `ghostty/`, check out the commit, rerun the prefetch
  script, rebuild, and commit the pin.
- **Notifications**: macOS native notifications need a `.app` bundle (`cargo run` silently
  disables them); Windows toasts need the Start-menu shortcut `soprano-notify` creates at
  launch.
- **App identity & test overrides**: release (`com.soprano.app`) and dev (`com.soprano.dev`)
  keep distinct state, sockets, and notification permissions. Override in tests with
  `SOPRANO_APP_ID`, `SOPRANO_DATA_DIR`, `SOPRANO_RESOURCES_DIR`, and `SOPRANO_CONFIG`.

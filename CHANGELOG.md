# Changelog

All notable changes to Soprano are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this
project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html). The number
in each released heading matches `[workspace.package] version` in `Cargo.toml`, which is
the single source of truth for the version shown in **Settings ▸ About**.

## [Unreleased]

### Added
- **Thread Settlement (`⇧⌘S` / `settle-thread`)**: Settle finished agent threads out of the active inbox into a collapsed, searchable **Settled** shelf (zero running processes, closing idle room shells while keeping rooms with running commands alive in `Terminals`, and advancing focus to the next active thread). Click any settled row in the Inbox sidebar or Agent Dashboard (`⇧⌘D`) to read its on-disk transcript without spawning a process, click **Reopen** (or press `⇧⌘S` again) to resume the conversation with its saved model/effort options, or type directly into the settled preview's composer to auto-reopen and send immediately. `Save Workspace As…` moved from `⇧⌘S` to `⌃A` → `⇧S`.
- **Unfolding Thread Layout & Bidirectional Chat/Terminal Bridges**: Unified the main window around Soprano Agents' thread-first look — a flat attention-grouped **Inbox** sidebar (`Needs you`, `Working`, `Ready`, `Stopped`) with clickable `>_` terminal/outcome pills (`●` / `✓` / `✗`), a conditional `Terminals` section (for standalone shells and stopped-agent rooms with running commands), a 52 px unified **Thread Header**, and chrome-free single-pane rendering that progressively adds pane headers and dividers only when split. Press `⌘J` (`toggle-terminal`) to unfold or tuck a real per-room Ghostty bottom terminal without losing running processes (via per-room persisted `maximized_pane_id`), `⇧⌘J` (`maximize-terminal`, or `⌃A M` in a terminal) for full-viewport Neovim/terminal zen mode under a slim return bar with global attention count, and `⇧⌘O` (`workspace-overview`) for the on-demand session/window/pane tree. Added **Paste into terminal** on chat selections and fenced shell command blocks (sanitized, idle-terminal routing, protected paste confirmation when bracketed paste is off — never silently auto-executes) and **Quote in reply** (`⇧⌘Y` or floating pill) on terminal selections (never auto-sends).
- **Expanded iOS App & Mobile Server**: Added native multi-tab navigation (**Agents**, **Usage**, **Preview**), iPad `NavigationSplitView` + `⌘K` Quick Jump palette, multi-host computer switching, on-device voice dictation, Read Aloud playback bar, syntax highlighting in code blocks and diffs, inbox project grouping & swipe actions, offline reply outbox, queued prompt edit/remove, New Thread model/effort & isolated git worktree creation, full **Source Control & Diff Review** (stage/unstage, branch switcher, commit/push, tap-line inline review comments back to the agent), repository **File Browser** (search, code/Markdown/image preview), composer photo/file attachments & `@` file mentions, cross-agent **Handoff**, **Subagents** sheet, interactive remote **Terminal** over WebSocket (`/api/terminal/ws`), multi-account **Usage** tracking & switching, scheduled **Automations** toggles, and authenticated **Localhost Preview** proxy (`/preview/<port>/`).
- **Cross-Provider Agent Orchestration & Subagents Drawer**: Top-level Chat UI and terminal-mode agents (`claude-code`, `codex`, `opencode`, `agy`, `omp`, `hermes`) automatically receive Soprano's built-in `soprano-orchestrator` MCP server (`soprano orchestrator-mcp` / `soprano orchestrate`) with `orchestrator_capabilities`, `delegate_task` (supporting shared checkouts or isolated git worktrees, async auto-wake completion notifications, and synchronous wait mode), `task_status`, `task_list`, `task_send`, and `task_cancel`. A resizable side-by-side **Subagents** drawer (`⇧⌘B` / `toggle-subagents` in the main window's right sidebar and Agent Dashboard, plus the **Subagents** toggle in Chat UI tabs) displays all orchestrated and native subagents with provider icons, status badges, model/branch/verdict/duration/age rows, footer status counts, a `+` manual delegation form, and multi-tab live detail views with interactive follow-up composers.
- **Voice input in chats** (macOS 26 and later): a microphone beside the send button in the Chat UI and the Agent Dashboard composer. Click it, speak, and click again to type the transcript at the caret; `Return` sends the message once the transcript is in, `Esc` discards the recording. Speech is recorded and transcribed on the Mac, in whichever of your macOS languages fits best.
- **Edit from here** in chats: every message you sent has a button that takes the chat back to before it and puts the message back in the composer. Claude Code can also restore the files it changed since. Works with Claude Code and Codex.
- **Permissions button for Claude Code** in the Chat UI: the shield switches between **Full access** (the default), **Accept edits**, **Ask first**, and **Plan**, and a chat keeps your choice when it reopens.
- **Quote a reply** in the Chat UI and the Agent Dashboard: select text in an answer and click **Quote** to add it to the composer, with a comment on it in the Chat UI.
- **Comments on lines**: select lines in a diff or an open file and click **Comment** (or right-click a diff line and choose **Comment…**). Comments collect in the composer of the chat you last worked in and go out with your next message.
- **Usage limits in chats**: when Claude Code or Codex runs out, the Chat UI shows when the limit resets, keeps queued messages waiting, and offers **Resume at reset** and **Resume now**.
- **Edit queued messages** in the Chat UI: **Edit** puts a waiting message into the composer, and the queue waits until you save it or cancel.

### Changed
- **Refined Inbox Sidebar layout and hierarchy**: Unified horizontal alignment across the search field, full-width collapsible section headers (with semantic status dots, tabular count badges, and a hairline divider before **Settled** and **Terminals**), agent cards (cleaner borderless selection, subtle attention wash on **Needs you**, flush left-aligned thread titles with right-anchored provider marks), and slim **Stopped**, **Settled**, and **Terminals** rows.
- **Instant New Thread picker (`⌘N` / `⇧⌘P`)**: `⌘N` (`new-window`), `⇧⌘P` (`open-project`), and the Inbox `✎` button now open a unified non-blocking project and path picker (current project first, open projects, configured `projectDirectories`, live `~/path` Tab completion, and folder chooser) that starts a new chat thread room with your last-used agent and focuses the composer immediately; `⌘I` (`new-chat`) also launches your last-used chat agent, and **New Terminal Window…** stays available in `⌘P`.
- **Changed-files card collapsed by default**: the end-of-turn `N changed files` summary card in Chat UI timelines now starts collapsed to its header row; click the header to expand or collapse its file tree.
- **`⌘Q` no longer quits by accident** (macOS): the first press shows a hint; press it again or hold it for a second to quit. **Soprano ▸ Quit Soprano** still quits at once.
- **Workspace-Wide Performance Improvements**: Tuned release builds (`lto = "thin"`, `codegen-units = 1`, symbol stripping); accelerated terminal rendering and PTY throughput (inline cell text, batched Ghostty FFI reads, shaped-row caching across scrolls, zero-alloc sprite drawing, fast PTY escape scanning, and budgeted search without idle polling); made streaming chat Markdown and code highlighting incremental, cached `@` file mentions, moved Claude Code transcript replay off the UI thread, and added a persisted per-file cache for Usage Statistics alongside zero-I/O History search and batched OpenCode/Hermes indexing; added editor line-shape and find-match caching, fixed image tab per-frame cloning, merged Git status/ignored scans, and offloaded heavy explorer file operations; moved `StateStore` writes to debounced background flushing, cut redundant keychain reads and shared HTTP connections in Accounts, deferred `Symbols Nerd Font` and Mobile loopback startup off the blocking launch path, gated Mobile snapshots and idle timers (`Sidebar`, `PaneHeader`, `AgentDashboard`, `Orchestrator`, `WakeDetector`), viewport-culled `Picker` and Dashboard inbox lists, cached `Statistics` breakdowns, and plugged `MainView`/dialog subscription leaks.
- **One button for agent, model, and effort** in the Chat UI and Agent Dashboard composers: it shows the agent's logo, the model, and the effort level, and its picker switches all three. The separate agent button is gone. In the dashboard, `⇧⌘M` opens the picker and `⇧⌘E` opens it on the effort levels, and a new thread can search the models of every agent.
- **Faster New Chat Startup**: Chat tabs now spawn agents directly with a cached login-shell environment (skipping per-tab interactive shell startup), cache resolved `npx` MCP server binaries on disk, omit MCP servers from background model probes, pre-seed composer model/effort/permission chips from the persisted cache so new chats are interactive immediately, and keep empty chat timelines clean without the `"Send a message to start the conversation."` placeholder.
- **Chat UI Model & Effort Picker**: Added the harness logo to each model row in the model picker, and merged the effort/thinking selector into the same chip and a right-hand column inside the model dropdown. The column always shows the current model's levels, also while browsing another agent, and picking a model or level keeps the dropdown open at a fixed size (`→` / `←` move between models and levels, `Esc` closes).
- **Right Panel Surface Switcher**: Replaced the four separate Files / Changes / History / Subagents buttons in the main tab bar with a single right-panel toggle (`⌘L` / `toggle-right-sidebar`) and a T3-Code-style surface bar inside the right sidebar (open surface tabs with `×` close buttons, a `+` dropdown menu to open Files, Changes, History, or Subagents, an expand-width toggle, and a centered **Open a surface** launcher with `F` / `C` / `H` / `S` quick keys when all surface tabs are closed).

### Removed
- **Automations**: removed the scheduled Automations feature, including the sidebar entry, **Commands ▸ Automations**, the `⌘P` palette entry, the Automations page and editor, the `automations` setting in `settings.json` (existing entries are silently ignored), and the background scheduler.

### Fixed
- **Battery & idle CPU drain**: Put chat CLI processes in their own Unix process group and terminate the full group on shutdown (and wait before cleaning up throwaway model-probe folders) so spawned MCP servers and helper subprocesses can never orphan and spin in the background; shared one synchronized spinner clock across active windows and paused spinner/shimmer/elapsed-time GPU animations while Soprano is inactive, hidden, or under Reduce Motion; removed redundant 1 Hz running-command and idle notification timers; parked idle transcript/subagent pollers and backed off idle subagent discovery; and consolidated `GitBranchMonitor` onto a single shared OS file watcher across all open repositories.
- **Slash commands work anywhere in a Chat UI message and render inline badges**: The Chat UI `/` command menu now triggers after whitespace or opening delimiters anywhere in a message (not only at the start of a line) across all agents, Codex rewrites mid-message `/skill` and `$skill` references to Codex `skill` input items (skipping code blocks and paths), and sent or queued user messages display recognized slash commands inline with a tinted cube icon and command name.
- **Subagents cleared on New Chat and session resets**: Starting a new chat in an existing tab (`new-chat`), returning a chat to a plain terminal, closing a tab, or restoring a workspace now clears the previous session's orchestrated and native subagents (and closes stale subagent detail tabs) so a fresh chat never displays subagents from an earlier session.
- **Antigravity sign-in with unified Google sessions**: Adding or re-authenticating an Antigravity account now runs `agy login` instead of legacy `agy acp --login`, fixing the `unified Google session is active; run 'agy login' to sign in again` error while using browser loopback OAuth by default and automatically falling back to manual code entry when browser sign-in is unavailable.
- **Slash commands load at session start for Claude Code and Codex**: Claude Code chats now populate the `/` menu immediately from `initialize` (with descriptions and argument hints, preserved when `system/init` arrives) instead of staying empty until the first message, and Codex chats now load enabled skills via `skills/list` (refreshing on `skills/changed`) alongside `/compact` and `/review`, sending selected skills as Codex `skill` input items and routing `/compact` and `/review` to `thread/compact/start` and `review/start`.
- **Accounts & Usage (Antigravity & Claude)**: Antigravity usage lookups now send `X-Aicode-Account-Track` and `agy`'s CLI `User-Agent` so unified Antigravity logins resolve their real `7d gemini`, `5h gemini`, and `claude/gpt` quota windows instead of placeholder `0%` bars; Claude usage tracking now surfaces HTTP 403 organization/billing blocks (such as `subscription past due` or `OAuth not allowed for organization`) with background-poll backoff instead of hammering the endpoint into a 1-hour HTTP 429, honors full `Retry-After` cooldowns up to 1 hour even across manual refreshes and restarts, and persists recent usage snapshots across app restarts.
- **New chats start with the model and effort you picked last**: the Chat UI remembers the last choice per agent, so Claude Code no longer goes back to **Default (recommended)** and **Medium** in every new chat.
- Switching the Antigravity (`agy`) account now also works with `agy`'s new unified login, and open Antigravity and Claude Code chats restart on the new account once idle. Chats waiting for a usage limit restart too and send their held messages.
- Claude Code chats with full access no longer stop to ask about commands Claude Code cannot check for certain, such as an `rm` on a path with variables.
- Chats keep their model and effort level when Soprano or the agent restarts, instead of reopening on the agent's defaults.
- **Accounts & Usage**: expired or rejected OAuth sessions (such as an expired Claude Code refresh token) are now surfaced immediately as **Disconnected** with a `Session expired; re-authenticate` notice and a one-click **Re-authenticate** button in both the status bar usage popover and **Settings ▸ Accounts**, while connected accounts without usage data explain why (loading, rate-limited, or temporarily unavailable) instead of showing a generic `no usage data`.
- On Linux and Windows, `Ctrl+C` in terminal panes now reaches the running program (`^C` / `SIGINT`) instead of being intercepted by the window's `Copy` shortcut (`Ctrl+Shift+C` remains terminal copy).
- On Linux and Windows, `Ctrl+-` and `Ctrl+0` now zoom out and reset zoom alongside `Ctrl+=` and the `Ctrl+Shift` variants.
- **Statistics** (`⇧⌘U`) now tracks Claude Code, Codex, and OpenCode alongside Antigravity,
  omp, and Hermes, estimates API-equivalent costs and prompt cache savings for models whose
  transcripts only record token counts (including Antigravity's `gemini-4-neon`, Codex
  context tiers, and Claude Code advisor iterations), and formats sub-cent chart axis ticks
  without duplicate `$0.01` labels.
- Agent rows again highlight and respond to clicks across the full width of the sidebar.
- Switching projects and opening or closing files and diffs no longer waits for file watchers.
  The left sidebar skips drawing offscreen rows.

## [0.7.1] - 2026-12-12

### Fixed
- The file explorer now updates Git status after `git init` or removal of `.git` even
  when the file system reports several changes together.

## [0.7.0] - 2026-12-12

The v0.7.0 build stopped during testing. The changes below ship in v0.7.1.

### Added
- **Manage Accounts** shows banked Codex resets and their expiry dates, lets you redeem one after confirmation, and opens Claude Usage to check for free resets.
- **New Chat in This Tab** starts fresh with any Chat UI agent in the same folder. Resume the previous conversation from **History** (`⇧⌘H`).
- **Universal Chat UI (`soprano` / `soprano chat [agent]` and in-chat agent switcher)**: type
  `soprano` (or `soprano chat [agent]`) in any local Soprano terminal to open Chat UI in the
  shell's folder with your last-used agent pre-selected; switch between installed agents
  (Claude Code, Codex, Antigravity, omp, OpenCode, Hermes) at any time from the composer's
  **Agent** chip or by searching across all agents' models in the **Model** picker, keeping
  earlier turns visible above a `Switched to <Agent>` divider and passing a compact context
  handoff to the new agent.
- **Multi-account switching for Claude, Codex, and Antigravity**: add multiple logins per
  LLM provider in **Settings ▸ Accounts** (`⌘P` → *Accounts* or **Manage Accounts…** from
  the status bar popover) and switch accounts in one click directly from the status bar
  usage popover or Settings.
- Manage shared instructions, skills and MCP servers for local agents in **Settings ▸ Agent Setup**, including a one-time import from your existing setup.
- **Native iPhone app**: a SwiftUI app in `ios/` for Soprano's mobile access (pair by
  scanning the code from **Settings ▸ Mobile** in the app, follow agents live, approve,
  answer, reply, steer, stop and start threads); build and install it with a free Apple ID
  through `scripts/ios.sh device`, or run it in the Simulator with `scripts/ios.sh sim`.
- **Full-width Chat UI layout option**: choose **Default** (centered column) or **Full width** (full pane/window width) in **Settings ▸ Chat UI ▸ Layout** (`chatUi.width`: `"default"` or `"full"` in `settings.json`); applies live to Chat UI tabs and the Agent Dashboard.
- **T3 Code Dark theme**: added T3 Code's default dark theme (`t3-code-dark`) to **Settings ▸ General ▸ Theme** and the `"theme"` setting.
- **Return from Chat UI to a terminal with double `Ctrl+C`**: pressing `Ctrl+C` twice within
  1.5 seconds in a Chat UI tab stops the agent and turns the tab back into a plain shell
  terminal in the same folder (the first press shows a brief hint; any other key cancels it).
- **Agents typed into a terminal open in Chat UI**: with **Settings ▸ Chat UI** on
  (`chatUi.enabled`), a plain `claude`, `codex`, `omp`, `opencode` or `agy` typed at a shell
  prompt on macOS or Linux turns that terminal into the agent's chat, unless the agent is set to
  **CLI** there (`chatUi.agents`). A start with a prompt, a subcommand, a conversation to resume
  or other options stays in the terminal, and so does one in a shell with background jobs or with
  another account (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`, …) than Soprano's own.
- **History follows Chat UI**: with **Settings ▸ Chat UI** on, resuming a session from **History**
  (`⇧⌘H`) opens its chat, unless the agent is set to **CLI** there. **Resume in Terminal** opens
  one session in its CLI.
- **Enter subagents in Chat UI**: double-click any subagent row in the **Subagents** section
  above the composer (or under a Chat UI tab in the sidebar) to open its full transcript
  inline with live updates while it runs, `⌘F` find support, and a **Back** header (`Esc`
  returns to the parent conversation).
- **Subagent activity in the sidebar and Chat UI**: when Claude Code, Codex, omp, OpenCode,
  Hermes or Antigravity start subagents, each one appears under its agent's row in the
  sidebar (and in the Agents section) with its status pill and what it is doing now; a
  pane's chevron folds them away. Chat UI tabs get a **Subagents N** section above the
  composer listing every subagent of the conversation; click one to see its latest steps
  (Antigravity records only the delegation and its result, not a subagent's own steps).
- **Hermes Agent (`hermes`) support**: a built-in `hermes` profile with the `⌘6`
  (`launch-hermes`) shortcut and Hermes icon, starting with `--yolo`; first messages for
  Agent Dashboard threads and **Automations** through `hermes chat --query`; live status
  from Hermes' own OSC 7501 reports and its session from OSC 7577 Program Resume reports
  (authenticated with a per-pane `OSC7577_TOKEN`), so a `hermes` typed into any terminal
  becomes a Hermes tab that resumes its exact session, in its Hermes profile, on restore;
  **Chat UI** over `hermes acp`; and Agent Dashboard timelines, Session History and
  **Statistics** read from Hermes' session store (`~/.hermes/state.db`).
- **Automatic Claude Code account selection on launch**: choose **Automatic** under
  **Settings ▸ Accounts ▸ Claude · Claude Code** to check usage across your Claude Code
  subscriptions when launching a Claude Code pane (CLI or Chat UI) and automatically switch
  to the account with the most remaining headroom (lowest tightest-window usage).
- **Vim mode in the built-in file editor** (on by default; toggle in **Settings ▸ General ▸
  Editor** or `"editor": { "vimMode": false }` in `settings.json`): Normal, Insert, Visual,
  and Visual Line modes with a block cursor, toolbar mode badge, counts, motions
  (`h`/`j`/`k`/`l`, `w`/`W`/`b`/`B`/`e`/`E`, `0`/`^`/`$`, `gg`/`G`, `Ctrl+d`/`u`/`f`/`b`,
  `f`/`F`/`t`/`T`/`;`/`,`, `%`), operators (`d`, `c`, `y`, `>`, `<`, `r`, `~`, `x`/`X`,
  `p`/`P`, `o`/`O`, `J`, `u`/`Ctrl+r`), text objects (`iw`/`aw`, quotes, `()`/`[]`/`{}`/`<>`),
  and `/` / `n` / `N` / `*` search. Typing `jk` in Insert mode returns to Normal mode like
  Escape.
- **Git branch switcher in the composer**: click the `[GitBranch] <branch>` chip beneath the
  Chat UI or Agent Dashboard composer to search local branches, see relative last-commit
  times and branches already checked out in other worktrees, copy the current branch name,
  or switch branches when the working tree is clean (warns when uncommitted files block
  switching).
- **Mobile PWA over Tailscale**: enable private mobile access in **Settings ▸ Mobile**
  (`mobile.enabled` / `mobile.port` in `settings.json`) to serve an installable PWA over
  `tailscale serve` HTTPS, pair phones with a single-use QR code, manage/revoke paired
  devices, monitor all agents grouped by status, approve tool calls, answer questions,
  reply to threads, and start new threads from your phone. The phone app follows the
  desktop theme and shows each thread as a live conversation: Markdown answers, foldable
  commands, diffs and tool calls, approval and question cards above the composer, model
  and thinking pickers, and a Stop button for a chat agent's running turn. An open thread
  updates in place as the agent works, keeping the scroll position and opened rows.
- **Orca-style composer in Chat UI and Agent Dashboard**: updated both composers with `@`
  file-mention autocomplete (fuzzy-searching project files with `↑`/`↓` and `Tab`/`Enter`),
  a `+` button to attach files via the OS file picker, a left-aligned shield permissions
  dropdown (amber when bypassing approvals) paired with right-aligned `Model Thinking ⌄`
  controls, and a host / folder · checkout kind / git branch context strip beneath the card.
- **Open in VS Code**: `⌃A` → `V` (`open-in-vscode`, also in the command palette) opens
  the active tab's directory in Visual Studio Code.
- **Chat UI for all built-in agents**: native Chat UI now supports **Claude Code**
  (`stream-json`), **Codex** (`codex app-server`), **OpenCode** (`opencode acp`), **omp**
  (`omp acp`), and **Antigravity** (`agy acp`). Configure global and per-agent default launch
  modes (`Chat` vs `CLI`) in **Settings ▸ Chat UI** (`chatUi.enabled` / `chatUi.agents` in
  `settings.json`), switch any open local agent tab between Chat UI and its terminal CLI
  preserving its conversation (`⇧⌘I` / `toggle-chat-ui` or the pane header toggle button),
  and search inside a chat timeline with **Find in Chat** (`⌘F` while focused in a chat, or
  `⌃A` → `F` / `find-in-chat`).
- **Antigravity (`agy`) agent support**: built-in `agy` profile with `⌘5` (`launch-agy`)
  shortcut, Antigravity icon, automatic `--dangerously-skip-permissions`, interactive launch
  prompts (`--prompt-interactive`) for Agent Dashboard threads and automations, exact session
  resume (`--resume`), native OSC 7501 status and notification integration, remote machine
  stand-in, `resources/AgentHooks/agy-hooks.json` lifecycle hooks template, Agent Dashboard
  transcript decoding, Session History indexing, **Settings ▸ Accounts** management and live
  rate-limit tracking in the status bar & usage popover (for both `agy` CLI logins and `omp`'s
  `google-antigravity` provider), and token/request tracking in **Statistics**.
- **Agent Session History** in the right sidebar (**History** toggle, `⇧⌘H` /
  `toggle-session-history`, or `⌘P` → *Toggle Session History*): indexes past Claude Code,
  omp, Codex, and OpenCode sessions with an incremental cache, scopes them to the focused
  pane's **Workspace** (current worktree/folder), **Project** (all worktrees of the same
  git repo), or **All**, searches across titles, models, branches, and full conversation
  text with matching snippets, expands cards to preview recent messages, and resumes any
  session directly in a split pane, new tab, or chat.
- **New threads from the Agent Dashboard**: the pencil button, `N`, or `⌘N` starts an agent
  with your first message — "What should we build in *project*?" picks the folder (the
  projects open in your windows, the `projectDirectories`, or any folder) and the chip in
  the composer the agent (Codex, Claude Code, OpenCode, or omp; custom agents and ones
  behind a `launchScript` are not offered; the last choice is
  remembered). The thread opens as a tab of the window that already works on that project,
  or in a new window named after it, without moving what the main window shows.
- **Model and thinking level in the Agent Dashboard**, as in Soprano Agents: an omp thread
  runs as a chat, and its composer shows the model and the thinking level. Click the model
  or press `⇧⌘M` to search omp's models, the level or `⇧⌘E` to change how hard it thinks —
  before the first message of a new thread or at any time while it runs. A new omp thread
  starts with what the last one started with.
- **Images and files in the Agent Dashboard's composer**, for a new thread or a reply:
  paste a copied image or copied files (`⌘V`), or drop files onto the composer. Images
  show as thumbnails, other files by name, each with a ✕ to take it out again. The agent
  gets their paths at the end of your message; a pasted image is kept as a file in the
  app's data folder (`attachments/`), so every agent can read it.
- The Agent Dashboard's inbox has a **Search** (`/`) and folds: click **Needs you**,
  **Working**, **Ready**, or **Stopped** to hide its threads; Stopped starts folded.
- **Linux and Windows.** Soprano now runs on macOS, Linux (x86_64 and arm64) and Windows
  10+. Releases ship a macOS DMG, Linux tarballs with a desktop entry, and a Windows zip.
  On Linux and Windows `⌘` shortcuts are `Ctrl+Shift` (`⇧⌘` is `Ctrl+Shift+Alt`), `⌃`
  shortcuts stay `Ctrl`, and pane jump hints use `Alt+Shift`; Settings, the palette and the
  status bar show the real keys.
- Splits get their own tabs from the mouse: every pane header has a **+** whose menu opens
  a terminal, browser, agent, agent chat, or Markdown file as a tab of that split (also
  **New … in This Pane** in the command palette). The palette lists **New Pane Tab**,
  **Next Pane Tab**, **Previous Pane Tab**, and **Close Pane Tab**: `⌃⌘T` / `⌃⌘→` / `⌃⌘←` / `⌃⌘W`
  (`new-pane-tab-direct`, `next-pane-tab-direct`, `prev-pane-tab-direct`,
  `close-pane-tab-direct`), or `⌃A` → `⇧T` / `>` / `<` / `⇧W` as before.
  Crowded pane tabs shrink to share the header, then scroll and keep the active tab in
  view, instead of running under its buttons.
- **Agent chat**: `⌘I` (`new-chat`), the sidebar **+** menu, or `⌘P` → *New omp Chat*
  opens omp as a chat instead of a terminal — beside the focused pane, as a tab of it, in
  a new tab, or in a new window. It looks and works like Soprano Agents' chat: message
  bubbles, Markdown answers, each turn's work and diffs under **Worked for**, a card of
  the files it changed, and a floating composer with approvals (**Decline** / **Approve**),
  omp's questions (number keys pick), the plan, a `/` command menu, model, thinking and
  mode pickers, and a context ring that compacts. Return sends, or queues while omp works;
  `⌘Return` steers the running turn and `Esc` stops it. Chats report status and notify
  like agent panes, appear in the Agent Dashboard, and reopen their conversation after a
  restart.
- **Automations**, like Orca's: the top of the sidebar, **Commands ▸ Automations**, or
  `⌘P` → *Automations* lists prompts an agent (omp, Claude Code, Codex, or OpenCode) runs
  on a schedule — hourly, daily, weekdays, weekly, or any cron expression — in a folder or
  a fresh git worktree, with an optional precheck command, a grace period for runs missed
  while the Mac slept, and a fresh or reused agent per run. Each run works in its own
  window in the **Automations** session without switching to it, skips the agent's
  approval prompts, keeps the agent's final reply, notifies you when it is done or needs
  you, and closes its window if you never opened it. Start from a template, **Run Now**,
  pause, edit, and read each run's report in its history; automations live under
  `automations` in `settings.json`.
- **Open in Soprano Git** (`⌃A` → `G`, the command palette, or **Commands ▸ Open in
  Soprano Git**) opens the active tab's Git repository in Soprano Git, or selects its tab
  there when it is already open. The Explorer's **Open in** menu lists Soprano Git too.
- **Settings ▸ Accounts** (also `⌘P` → *Accounts*) keeps several Claude and Codex
  logins, like Orca: **Add Account** signs in through the browser, with
  **Re-authenticate** and **Remove**. omp keeps every account and balances them — mark
  one **Preferred** and new omp panes try it first, falling back when it runs out.
  Choosing a **Claude Code** account signs `claude` in with it on this Mac (**System
  default** brings its own login back); a chosen **Codex CLI** account gives new `codex`
  panes their own `CODEX_HOME` while sessions, config, and skills stay shared.
- The status bar shows each provider's tightest usage limit, e.g. `Claude 18% · 3h 5m`;
  click it for every account's 5-hour and weekly usage and **Manage Accounts…**.
- A right sidebar with Orca's file **Explorer** for the focused pane's project: a
  lazily loaded tree with git status letters, ignored-file dimming, a **Find files**
  filter, inline new file/folder and rename, Trash-backed delete with undo, drag and
  drop (onto terminals, folders, or Finder), and a context menu. Toggle and focus it
  with `⇧⌘E` (`toggle-explorer`), the **Toggle Explorer** palette command, or the
  icon at the end of the top tab row; drag its edge to resize it.
- Files open in Soprano: clicking one in the Explorer opens a syntax-colored editor in a
  split beside the focused pane, which later files join as tabs (a slanted preview tab
  the next file replaces; double-click or edit to keep it), with line numbers, find
  (`⌘F`), undo, and save (`⌘S`). Modified tabs show `●`; changes from agents land in
  unmodified editors, and closing or quitting asks before unsaved changes are lost.
  Images are shown; renaming in the Explorer moves open tabs along.
- Every pane tab has its own **×**, shown on the active tab and under the pointer, so a
  tab closes without switching to it first; the **×** at the header's trailing edge
  still closes the active tab.
- A **Source Control** tab in the right sidebar, after Orca's, lists the focused pane's
  git changes under Conflicts, Changes, Staged Changes, and Untracked Files with status
  letters and `+`/`−` line counts. Clicking a file opens its diff beside the focused pane
  as a preview tab: the whole file with changed lines tinted and the changed words
  highlighted, syntax colors, inline or side-by-side, and previous/next change (`⇧F7` /
  `F7`). Diffs follow the disk and restore with the workspace. Toggle and focus it with
  `⇧⌘G` (`toggle-source-control`) or the **Toggle Source Control** palette command.
- `⌘L` (`toggle-right-sidebar`) shows or hides the right sidebar; a focused browser
  pane keeps `⌘L` for its address bar.
- `omp web`, also available in the `⌘P` command palette, opens an editable,
  Soprano-owned ompweb workspace in your default browser, with local sessions,
  projects, files, and settings; its source ships in `web/`, and normal omp
  commands still use your installed CLI.
- Launch omp (Oh My Pi) with `⌘4`; its pane reports turn and approval status,
  notifies when input is needed, and resumes its recorded conversation on restart.
- Reopening Soprano resumes recorded Codex, Claude Code, and OpenCode conversations
  in their panes and restores the selected session; **Restart** resumes the recorded
  conversation too.
- Window tabs show a compact badge counting open agents in every tab of the window,
  including hidden pane tabs, with status colors and a breakdown on hover.
- Tabs: a second row under the window tabs where each tab holds its own split layout,
  named after its focused pane and showing the same agent badge as window tabs. Switch
  with `⌃Tab` / `⌃⇧Tab`, open with `⌘T`, `⌃A` → `T`, or `+`, close with `⌃A` → `W`, `×`,
  or a middle-click (**New Tab**, **Next Tab**, **Previous Tab**, **Close Tab** in the
  palette; `new-tab-direct`, `new-tab`, `close-tab`, `next-tab`, `previous-tab` in
  `settings.json`). Focusing a pane in another tab switches to it, the status bar shows
  `Tab n` in windows with several tabs, and tabs restore with the workspace.
- **Hide window tabs** in **Settings ▸ General** (`"hideWindowTabs"`) is on by default:
  the tab row sits on top, and you switch windows from the sidebar, `⌃1`…`⌃9`, or `⌘F`.
- Turning it off shows windows as numbered tabs above the terminals, with the active tab
  highlighted, clickable switching, a **+** button, and trackpad or scroll-wheel
  scrolling (no scrollbar) when the row fills up. The tabs remain visible with the
  sidebar or macOS window bar hidden.
- Named live sessions group windows: create one with `Ctrl+A` then `Shift+C`,
  switch with `Ctrl+A` then `S` or the sidebar selector, and use `Ctrl+A` then `C`
  to create windows inside it. Window navigation stays within the current session,
  and switching sessions preserves their running terminals, tabs, and layouts.
- A light appearance: **Settings ▸ General ▸ Appearance** has a System / Light / Dark
  control that follows macOS or keeps Soprano light or dark (`"appearance": "system"`,
  `"light"`, or `"dark"` in `settings.json`; `system` by default).
- An opt-in uptime at the end of the status bar (`Up 2:14:07` since launch), switched on
  under **Settings ▸ General ▸ Appearance** or with `"statusBar": { "uptime": true }` in
  `settings.json`.
- Terminals running a command — `npm run dev`, a build, an editor — show it: `RUNNING`
  with a cyan dot in the pane header, a cyan `●` on its pane tab, `RUNNING` on its
  sidebar row, and a cyan count badge on its tab and window tab. It clears when the
  shell is back at its prompt, using ghostty's shell-integration prompt marks.
- In the Agent Dashboard, `Tab` jumps into the reply field and `⇧Tab` returns to the
  agent list, keeping the typed reply.
- A **Collapse All Windows** button next to `+` in the left sidebar's WINDOWS header
  folds every window group at once; it dims while all of them are already collapsed.
- The Agent Dashboard shows OpenCode agents as a timeline read from OpenCode's own
  session database, like Claude Code, Codex, and omp: prompts, replies, reasoning, one
  line per tool call with its diff, and interruptions.
- `opencode` typed into a Soprano terminal reports in too once
  `./scripts/install-opencode-plugin.sh` links Soprano's plugin into
  `~/.config/opencode/plugins`.
- **Terminals on other machines.** Add a computer you reach over SSH with
  `soprano machine add <name> [user@host]` (also `machine list` / `machine remove`),
  **Add Machine…** (command palette, sidebar **+** menu), **Settings ▸ Machines** (which
  checks each login), or `"machines"` in `settings.json`. Then type
  `soprano <name>` (or `soprano ssh <name>`) in a terminal to continue it there, press
  `Ctrl+A` then `Shift+M` (**Terminal on Machine…**), or pick **New Terminal on <name>** in
  the command palette or the sidebar's **+** menu. The terminal runs inside a private tmux
  session on the machine, reconnects when the connection drops and keeps running while this
  computer sleeps; splits, tabs and agents opened from it run there too. Nothing needs
  setting up on the machine: Claude Code, Codex, omp and OpenCode report their status with
  banners there whether Soprano started them or you typed them, Codex approvals included,
  and a machine that asks for a password asks once.
- Claude Code, Codex, omp and OpenCode report their status in the sidebar when they send
  it themselves with OSC 7501 (the Program Status Protocol), also outside Soprano's hooks.
- **Statistics** (`⇧⌘U` (`statistics`), the sidebar's **Statistics** row, the **Commands**
  menu, or the command palette), as in Soprano Agents: omp's requests, tokens and estimated
  API-equivalent cost over 24h, 7d, 30d, 90d or all time, as Cost or Tokens, with cache
  savings, a stacked chart per hour, day, week or month (hover a bar for its numbers) and
  breakdowns by model, project and agent; click a model to filter the board. `1`–`5` pick
  the period, `C` / `T` switch Cost / Tokens, `Esc` closes.
- **Resizable Agents section in the sidebar**: drag the line between the window list and
  **Agents** to give either more room; the split is remembered across launches, and a
  double-click on the line splits the height in half again.
- **Move panes and tabs around**: drag a pane by its header onto the edge of another pane
  to put it there, onto a tab to join that tab, onto a window in the sidebar to make it a tab
  of that window, or onto the sidebar's **Windows** header for a window of its own. Drag a
  tab to reorder the row, onto another pane to merge its whole split into that tab, or onto
  a window. Right-click a pane header or a tab for the same moves (**Move to New Tab**,
  **Move to New Window**, **Move to Tab**, **Move to Window**, **Merge into Tab**), also in
  the command palette. Terminals and agents keep running while they move.

### Changed
- Long chats reuse earlier messages during streaming, batch bursts of Codex output and keep less duplicate data in memory.
- The sidebar stays responsive while Git branch watchers start or stop when you switch projects. The Agent Dashboard scans transcript folders once per refresh batch.
- Chat tabs use less background CPU while waiting or hidden. On macOS and Linux, supported shared MCP servers can run without keeping an extra npm process open.
- **History resumes in a new tab by default**: double-clicking a session, pressing `Return`,
  or choosing **Resume**, **Resume in Chat**, or **Resume in Terminal** in **History** (`⇧⌘H`)
  now opens the resumed session in a new tab instead of a split pane; **Resume in Split Pane**
  (and **Split Pane** in expanded cards) remains available when you want a split.
- **Control-hold shortcut hints moved from Windows to Agents**: holding `⌃` now reveals
  `⌃1`…`⌃9` jump hints on the first nine agents in the sidebar's **Agents** section instead
  of showing hints on windows/panes or expanding collapsed windows, and `Ctrl+1`…`Ctrl+9`
  (`select-agent-1`…`select-agent-9`) now jumps directly to the matching agent (replacing
  `select-window-1`…`select-window-9` and `⌃⇧` pane jump hints).
- **Compact work log by default in Chat UI**: tool groups, live running steps, file diffs, and
  finished turns (**Worked for …**) now start collapsed in Chat UI instead of expanding every
  command inline; click any summary, live work line, diff, or fold to expand its details.
- **Switch Between Chat UI and Terminal** (`⇧⌘I`, `toggle-chat-ui`) and the pane header's
  mode toggle now also work on an agent you typed into a terminal (`omp`, `codex`,
  `claude`, `agy`, …) once it has reported its conversation through its Soprano
  integration: the conversation continues in Chat UI, and switching back opens the agent's
  own CLI. When a tab can't switch yet, `⇧⌘I` shows why instead of doing nothing.
- **Find Window** (`find-window`) moved from `⌘F` to `⇧⌘F`, so `⌘F` always reaches the
  focused terminal, browser, editor or chat; **Find in Chat** (`find-in-chat`) moved from
  `⇧⌘F` to `⌃A` → `F`. Rebind either under **Settings ▸ Keyboard Shortcuts**.
- **Agent icons in the New Tab menu**: the `+` menu of a pane header and of the tab row shows
  each agent with its own icon (Codex, Claude Code, Open Code, omp, Antigravity) instead of
  one generic chip.
- **New Window directory picker**: **New Window…** (`⌘N`, the window tab row's `+` button,
  the sidebar `+` menu, and the command palette) now asks for a directory with a searchable
  picker listing the current directory, open workspace folders, configured
  `projectDirectories`, typed paths with `Tab` subdirectory completion, and **Choose
  Directory…** for the OS folder dialog. `⌃A` → `C` (**New Window Here**,
  `new-window-current-directory`) continues to open immediately in the active terminal's
  directory.
- **Rich attachments in chat messages**: pictures and files attached to user messages in
  Chat UI and the Agent Dashboard now render as clickable image thumbnails and file chips
  above the message bubble (with full paths in hover tooltips) instead of showing raw file
  paths in the chat text.
- **Icon-only right-sidebar toggles**: the **Files**, **Changes**, and **History** toggles
  at the end of the tab row now render as icons only, showing their name and shortcut
  (`⇧⌘E`, `⇧⌘G`, `⇧⌘H`) in a tooltip on hover.
- **Chat UI and Agent Dashboard timeline**: the conversation viewport now stops cleanly above
  the composer instead of scrolling behind the input box and bottom metadata bar.
- **The tab row's `+` asks what the new tab holds**: a terminal, a browser, any agent, an
  omp chat, or a Markdown file, as the pane header's `+` does, instead of always opening a
  terminal. The `new-tab` shortcut still opens a terminal right away.
- **Terminal zoom applies to every terminal**: `⌘=` / `⌘-` / `⌘0` (`zoom-in`, `zoom-out`,
  `zoom-reset`) resize all terminals in the app at once, and terminals opened afterwards
  start at the zoomed size, instead of only the focused one changing.
- **Every agent starts with its approval prompts skipped** ("bypass permissions"), not
  only automation runs: Claude Code (`--dangerously-skip-permissions`), Codex
  (`--dangerously-bypass-approvals-and-sandbox`), omp (`--auto-approve`, its chats
  `--approval-mode=yolo`), and OpenCode (`--auto`), in tabs, Agent Dashboard threads,
  restarts, and on other machines. There is no exception for these agents: an approval
  option in their `args` (`--permission-mode`, `--ask-for-approval`, `--sandbox`,
  `--approval-mode`) is replaced by the bypass, and an omp chat no longer reads omp's
  `tools.approvalMode`. Agents you type into a terminal, agents with an id of your own,
  and `launchScript` agents are started as you wrote them.
- **Pane header buttons always show**: Split Right, Split Down, Close, and Maximize (in a
  split window) stay in the pane's header instead of appearing only while the mouse is over it.

- Soprano is rewritten in Rust with GPUI and Ghostty's terminal core (libghostty-vt), and
  takes [Herdr](https://github.com/herdrdev/herdr-app)'s look: windows and agents listed in
  a dark chrome sidebar, pill tabs with Files / Changes toggles, rounded pane cards with an
  accent focus ring and a slim header, and a status bar along the bottom. Sessions,
  windows, tabs, panes, keybindings, `settings.json`, agent hooks, the CLI and saved
  workspaces work as before; workspaces, window size, sidebar widths and account choices
  from the previous build carry over on first launch.
- The interface uses the bundled Geist and JetBrains Mono fonts on every platform.
- The in-app browser uses the platform web view: WebKit on macOS, WebView2 on Windows,
  WebKitGTK on Linux.

- Sidebar panes sit indented under their window's name, with a thin guide line from the
  name down to the window's last pane, so it is clear which window each terminal or agent
  belongs to.
- Soprano now looks like Soprano Agents: the left sidebar reaches into the title bar with
  the sidebar toggle and session switcher, a Search row, windows as "name N ⌄" sections,
  and agents as cards with a project monogram and a status pill (Working with its
  duration, Approval, Input, Failed, Done) instead of uppercase labels; the right
  sidebar, window and layout tab rows, pane headers, status bar, the Agent Dashboard
  (whose conversation now reads like a chat), the Automations page and its editor, the
  editor, diff, Markdown and browser panes, the Settings screen (now a card over the
  window, with a searchable shortcut list and per-row reset buttons), and every dialog
  (unsaved changes, close session, rename prompts, paste confirmation) follow the same
  look. Diff panes keep line selection and ⌘C, plus a right-click Copy Line / Copy File
  Path menu.
- Agent notifications are cleaner, like Soprano Agents': a short title saying what the
  agent wants (`Claude Code finished`, `Codex needs approval`, `omp needs input`) over
  the conversation's name, with no location subtitle or quoted reply. Each tab keeps one
  banner, so a new one replaces the last instead of piling up in Notification Center.
- The Agent Dashboard is laid out like a mail client instead of a stack of terminals: a
  sidebar groups agents under **Needs you**, **Working**, **Ready**, and **Stopped** in
  place of the four summary figures, and the selected agent gets a toolbar
  (**Timeline** / **Terminal**, **Show details**, **Open**, **Stop**, **Restart**). The
  timeline reads as a conversation in a readable column, each answer under the agent's
  name with every run of tool calls in one card; a live terminal sits in its own card;
  what the agent is doing now moves above the reply field; and **Jump to latest** (`G`)
  appears once you scroll back.
- The left sidebar is quieter: shells are named by their folder instead of their
  `user@host:~/path` prompt title, agents by their task without omp's `π >` or Claude
  Code's spinner, and a branch shows only when it is not the repository's default. Plain
  shells lose their gray dot, most rows fit on one line, and spacing groups panes by tab
  and window instead of `Tab n` on every row. The session picker lost its bezel.
- Agent Dashboard entries follow suit: each is named by the agent's task (its name before
  it has one) over `omp · folder · ⎇ branch — what it is doing`, and the detail header
  reads the same, instead of `Window ▸ omp` over the full path.
- The left sidebar scrolls the selected window into view when switching through the
  Agent Dashboard, Find Window, or window shortcuts, while background updates leave
  manual scrolling alone.
- The Agent Dashboard shows Claude Code, Codex, and omp agents as a live timeline read
  from their own transcripts instead of a copy of the terminal screen: prompts, rendered
  replies, one line per tool call with its diff, and a line saying what the agent is
  doing right now, which its row in the list repeats. `⇧J` / `⇧K` scroll it, `[` / `]`
  jump between prompts, `O` adds thinking, commands, and full output, `G` follows the
  newest entry, and `T` (or **Terminal**) switches to the live terminal, which plain
  terminals and other agents keep showing.
- New **Folio** design for the whole app, in **Folio Paper** (light) and **Folio Ink**
  (dark): New York titles, SF Pro interface text, SF Mono for paths and code, rounded
  panels and controls, and single hairline dividers.
- **Folio** is the new default theme (`"theme": "folio"`): Folio Paper while the app is
  light and Folio Ink while it is dark, switching live with macOS; `folio-paper` and
  `folio-ink` pin one. The seven other themes stay dark.
- Status shows as a calm flat mark with an uppercase label in the status color: a ring
  for `STARTING`, `READY`, and `STOPPED`, a dot for `WORKING`, `RUNNING`, and
  `NEEDS INPUT`, and a diamond for `ERROR`.
- The active tab and the active Settings section sit on a raised tab, and the selected
  row in the sidebar, the command palette, and lists carries a pencil tick in the accent
  color.
- The accent color now marks only keyboard focus, the caret, matches in the selected
  row, and the `PREFIX` / `COPY` mode chip; primary buttons are ink.
- The focused pane has a raised header with an accent rule under it while the other
  panes sit under a light veil; a pane that needs you is framed in the attention color
  and never veiled.
- The status bar drops the `SOPRANO` brand and reads mode chip, `session › window ›
  pane`, counts with `N needs you` in the attention color, account usage, then
  `⌘P Commands` and `⌃A Prefix` hints.
- The `⌘P` command palette dims the window behind it, and clicking that window closes
  the palette; its shortcuts show as keycaps, one per chord.
- The prefix key in **Settings ▸ General ▸ Keybinding Behavior** is recorded instead of
  typed: click its keycap (or press `Space` on it), then press the new key; `Esc` keeps
  the current one. It writes `keybindings.prefixKey`.
- `soprano <file.md>` and `soprano markdown <file>` now open a reusable reader tab
  in the calling terminal's pane, keeping the shell running; `--new` opens a separate pane.
- The Agent Dashboard is a window of its own that looks and works like Soprano Agents:
  `⇧⌘D` (`agent-dashboard`) opens it, brings it forward while it is behind, and closes it
  while it is in front (`⌘W`, or `Esc` on the list, close it too), and it reopens where
  you left it. Agents are threads in an inbox — the project's monogram and name with the
  status pill, the task, and what the agent is doing right now — and the open thread is a
  chat: `project / task` over the conversation and a floating composer (`Return` sends,
  `⇧Return` adds a line), with **Open**, **Stop**, **Restart** and the detailed work log
  in the header. **Open** (`Return`) shows the agent in the main window and leaves the
  dashboard open; `Esc` in the composer returns to the list instead of closing.
- Redesigned the Settings screen (`⌘,`), laid out like the window itself: navigation on the
  left, and each page as its title (with `esc` and close) above a scrolling column of
  cards. **General** shows the themes as tiles in their own colors, reports
  `settings.json` problems in a notice at the top, and sorts its switches under
  **Window** and **Session**. **Keyboard Shortcuts** lists one shortcut per line in
  counted groups, keys drawn as keycaps, with the action's id in the name's tooltip.
  **Agent Profiles** lists each agent with its icon and command; click one to edit its
  fields. **About** leads with the app, its version and its links.
- `⌃A` → `T` / `W` now open and close tabs, so pane tabs moved to Shift: `⌃A` → `⇧T`
  opens a terminal tab inside the active pane and `⌃A` → `⇧W` closes the active pane
  tab (`new-pane-tab`, `close-pane-tab`); `⌃A` → `>` / `<` still cycle them. `⌃A` →
  `X` now simply kills the active pane with all its pane tabs.
- `⌘T` now opens a tab; a new terminal pane beside the focused one moved to `⌘D`
  (`new-terminal`).
- The app icon is rendered from an Icon Composer document, so macOS draws its tile
  shape, rim, and shadow like those of its own icons.

### Removed
- **omp account overlays and automatic launch-time Claude switching**: removed `omp`
  `--config` account preference overlays (`omp-accounts.yml`) and automatic launch-time
  Claude Code account selection; multi-account management now focuses on the three LLM
  providers (**Claude**, **Codex**, and **Antigravity**) with one-click switching.
- The Agent Dashboard's live terminal view and its **Timeline** / **Terminal** switch
  (`T`): a thread is its conversation. An agent without a readable transcript says so;
  **Open** shows its pane.
- Window depth: `⌃A` → `I` / `O`, the `‹ DEPTH n ›` pane header controls, the
  **Go In** / **Go Out** palette commands, and the `pane-depth-in` / `pane-depth-out`
  actions. Workspaces saved with depth layers reopen with each layer as its own tab.

### Fixed
- Clicking a local `file://` link in chat or the Agent Dashboard now opens Markdown in Soprano’s reader. Missing files show an error.
- **Claude account usage showing "no usage data"**: updated Claude OAuth token refresh and usage
  requests to use Claude Code's `claude-cli` User-Agent (avoiding Cloudflare HTTP 429 blocks on
  `platform.claude.com/v1/oauth/token`) and preserve granted scopes, added 401 refresh-and-retry,
  kept last-known usage visible across transient rate limits with `Retry-After` backoff, and
  wired periodic 5-minute background refreshes in the status bar.
- **Extra `Ctrl+C` presses after returning from Chat UI no longer abort shell startup**: pressing
  `Ctrl+C` more than twice to leave a Chat UI tab no longer interrupts `.zshrc` (Powerlevel10k,
  plugins, aliases, `PATH`) or other shells while the replacement terminal starts.
- **Chat UI audit**: a sweep of the Chat UI fixed about a hundred bugs and rough edges:
  - **Composer**: in narrow panes the Stop button, the context ring and the question buttons
    stay inside the composer, and the model, thinking and permission chips shrink instead of
    disappearing. Pressing 1–9 while the conversation has the keyboard picks a question's
    option. `⌥Return` adds a line again, and picking a `/` command or an `@` file can be
    undone with `⌘Z`. The `@` menu says "Indexing files…" while it loads. The menus close
    when the agent stops. A finished plan no longer reappears in the next turn.
  - **Keyboard and focus**: clicking a button or the space beside the composer keeps typing in
    the chat. `⌘1`–`⌘9` in the model picker pick a model instead of launching an agent.
    `⇧⌘G` in Find in Chat steps back instead of toggling Source Control. Find in Chat works
    on Linux and Windows (`Ctrl+Shift+F`, `Ctrl+Shift+G`, `Ctrl+Shift+Alt+G`). In the
    composer, the first `Esc` closes an open find bar and a second one stops the turn.
    Holding `⌘` shows Steer from anywhere in the chat.
  - **Conversation**: reading a streaming answer while scrolled up no longer snaps back.
    Opening a step that is already on screen no longer scrolls it or stops following. A
    changed chat zoom keeps the same messages in view. The conversation, long output and
    diffs show scrollbars. Find in Chat searches closed folds and work groups, keeps matches
    clear of its bar and no longer reflows the row. Command output, approvals and errors can
    be selected and copied. Clicking a changed file opens its diff for files outside the
    project and on Windows.
  - **Rendering**: bold text, headings and table headers render in real Geist weights (the
    Medium, SemiBold and Bold faces are now bundled, app-wide). Tables size their columns to
    their content. Inline code sits on a compact chip. Wrapped diff lines keep their gutter.
    Work-log rows line up on one edge and no longer reserve space for the hover time. Code
    shows in one font throughout. Chat zoom (`⌘=` / `⌘-`) also scales the chat's buttons,
    keycaps, status pills and the find bar.
  - **Agent sessions**: a second approval or question waits until you answer the first,
    instead of cancelling it. A reply from the Agent Dashboard or the phone to a chat waiting
    on an approval declines it and redirects the agent. A model or thinking level picked while
    a chat restarts is kept. Stopping a chat while it reopens a conversation, or a request the
    agent withdraws, no longer leaves the tab on Working, Approval or Input. When the agent
    crashes, its turn shows as failed with the reason, not "You stopped". A rejected steer is
    queued instead of lost. "Compacting context…" resolves. Queued messages no longer notify
    after every turn.
  - **Claude Code chats**: stopping a turn no longer shows it as failed. `AskUserQuestion`
    shows its question card. Replies keep coming after `/clear`. TodoWrite fills the plan
    strip. Edit diffs show real line numbers, and reopened conversations keep their edits.
    `/cost` and `/context` show their output.
  - **Codex chats**: the plan strip shows Codex's plan. Created files show as added and
    declined ones as declined. Long streaming output no longer slows the chat. Stopping right
    after sending works. Web searches name their query. Commands show without the
    `/bin/zsh -lc` wrapper. Tool rows show their arguments and output.
  - **Host**: a chat you are typing in no longer posts banners for its own turns. Hermes and
    Antigravity tabs switched back to their terminal CLI (`⇧⌘I`) report status again.
    Switching to Chat UI drops the CLI's spinner from the tab title. New Chat (`⌘I`) on a
    remote pane is labelled as the terminal agent it is. The Agents window keeps its composer
    on the conversation lane at every chat zoom, and its model picker opens on the current
    model.
- **Effort in Claude Code chats**: the composer's thinking chip now picks Claude Code's effort
  level (Low through Max, as the model offers them) in Chat UI and the Agent Dashboard, and a
  new Claude Code thread opens with the account's real models instead of the alias list. In a
  narrow pane the thinking chip of every agent stays as a brain glyph instead of disappearing.
- **Claude Code model picker in Chat UI**: lists the models your Claude Code reports, with its
  own names (Opus 5.5, Fable 5.2, Sonnet 5.5, …) instead of four generic aliases, keeps the
  picked alias after the first turn, and shows the Claude mark instead of omp's π.
- **Claude Code context meter in Chat UI**: shows the latest top-level API call's context
  occupancy against the active model's window instead of the cumulative multi-step turn total
  from `result.usage` (which could exceed 100 % on multi-tool turns).
- **Chat UI work log**: tool calls with multi-line titles (such as JS eval snippets) stay on
  one line instead of stacking inside the 24 px row and clipping vertically.
- `⌘C` (and **Edit ▸ Copy**) copies text selected in a Chat UI conversation or the Markdown
  reader again; the main window had been handing the copy to the active terminal, so with a
  chat or reader in front nothing was copied.
- **Agent forms in Chat UI** (omp's `ask` and other form questions): the questions come in
  the order the agent wrote them instead of sorted by field name, the form's own text shows
  above the question, and an option the form marks as default is selected from the start,
  so `Return` accepts it.
- **Interactive question choices in Chat UI across all agents**: questions from Antigravity
  (`agy acp`), Claude Code (`AskUserQuestion`), Codex, OpenCode, and omp now show each
  choice's human-readable `title` / `enumNames` label (wrapping long text cleanly) while
  sending the schema's wire `const` / `enum` value back to the agent, and recognize both
  `__other` and `_other` custom write-in fields.
- **Drag-and-drop and paste attachments in Chat UI**: dropping screenshots or files from
  Finder or the File Explorer onto a Chat UI composer or pane, or pasting copied images and
  files (`⌘V`), now attaches them as thumbnails and chips and sends their paths with your
  message (matching the Agent Dashboard composer).
- **Antigravity (`agy`) sessions now appear in Project and Workspace History**: real
  Antigravity transcripts omit a top-level `cwd`, so the history indexer now infers each
  session's repository root and branch from tool call paths (and rebuilds cached rows
  automatically). All chat-capable agents in History now offer **Resume in Chat**.
- **Zooming inside Chat UI** (`⌘+` / `⌘=`, `⌘-`, `⌘0`): zoom shortcuts now scale Chat UI
  conversations, Markdown replies, code blocks, diffs, and the floating composer alongside
  terminals — both in chat tabs and in the Agent Dashboard — without resizing sidebar chrome.
- **omp notifications show up again.** At the end of every turn omp's own desktop
  notification (OSC 9) arrived a few milliseconds after Soprano's report of the same turn,
  and macOS dropped both banners. Soprano now posts one banner for that moment.
- **Stop** in the Agent Dashboard keeps a Claude Code thread under Stopped, where **Restart**
  starts it again, and **Restart** keeps it a thread. Claude Code reports its own shutdown
  on the way out, which turned the tab into a dead plain terminal and took the thread off
  the dashboard. `/clear` and `/resume` in Claude Code no longer do that either.
- A click into an agent chat's composer puts the cursor there for every key. With the
  conversation scrolled behind it, the conversation took the keyboard: letters still
  arrived, but `⌘V`, `Backspace`, the arrow keys, and `Return` did nothing.
- Typing in an agent chat's model picker (or its thinking, permissions, or context menu)
  while any agent is working no longer jumps to the composer, where `Return` sent the
  half-typed model name to the agent as a message. Keys for the conversation (`J`/`K`,
  `[`/`]`) keep working while agents are busy, too.
- The Agent Dashboard's and the agent chat's composer are solid: the conversation no longer
  shows through and runs into what you type.
- When the thread open in the Agent Dashboard goes away because its agent quit, the
  composer lets go of the keyboard instead of sending what you type next to the thread that
  took its place.
- **Stop** and **Restart** in the Agent Dashboard are off for an agent you typed into a
  terminal (`claude`, `codex`, `omp`), where they did nothing: that tab is your shell.
- A Codex thread started with a first message shows **Working** during its first turn
  instead of sitting under Ready with "has not started a conversation yet".
- A thread that stays at Starting says where to look ("Still starting. Open it in its
  window: it may be asking something there.") — Claude Code asks whether to trust a folder
  it has not seen before it reports anything — and a thread of a reopened workspace that
  has not been started says "Open the agent in its window to start it." instead of asking
  for a Restart that is not offered.
- While a Claude Code or Codex thread asks for approval, the Agent Dashboard's composer
  says that your message is typed into that approval prompt, then `Return`.
- After Claude Code compacts a conversation, the dashboard no longer shows its summary of
  the earlier conversation as a message you wrote.
- A message sent into an omp chat's running turn with `⌘Return` (or **send now** on a
  queued one) that omp does not take in — while it compacts, or as a turn ends — is sent
  after the turn instead of being shown as delivered and lost.
- A `Ctrl+C` pressed again at the moment an agent exits can no longer swallow the report
  of that exit, which left the tab listed as an agent at a shell prompt (a reply from the
  dashboard was then typed into your shell).
- **Open** on a thread and a click on an agent's banner bring the main window in front of
  the Agents window, close Settings if it covers the panes, and give the tab the keyboard
  even when the file explorer had it. Quitting from the Agents window with unsaved files
  brings the save question forward instead of leaving it behind that window.
- With Powerlevel10k, pressing `Ctrl+C` again after quitting an agent no longer leaves its
  pane at a half-loaded zsh ("Powerlevel10k configuration file (~/.p10k.zsh) was not
  sourced", a `SIGINT(2)` prompt, no aliases). Powerlevel10k's instant prompt switched
  `Ctrl+C` back on while the rest of your `.zshrc` was still loading.
- A click into the Agent Dashboard's composer now puts the cursor there. With a thread
  open, the conversation under the composer took the keyboard back, so nothing could be
  typed unless you pressed `Tab` or `R` first; only a new thread's composer worked.
- An omp chat, and so an omp thread started from the Agent Dashboard, no longer asks for
  approval before every command while omp in a terminal runs the same command unasked.
- Soprano no longer closes when the pointer is over a work log line of an agent chat
  ("Read 3 files", a command, an edit). It happened in every chat tab, and most easily in a
  thread started from the Agent Dashboard once you opened its tab.
- When Soprano closes on its own, it now says why: `panic.log` in the app's data folder
  (`~/Library/Application Support/com.soprano.app/` on macOS) keeps the message, place and
  backtrace.
- An omp agent no longer drops out of the sidebar's Agents list and the Agent Dashboard for
  a few seconds after it starts working (its pane tab turned into a plain terminal until
  omp's next status report); in the dashboard the thread vanished, the chat column went
  blank, and the keyboard stopped responding.
- The Agent Dashboard never shows an empty chat column: without a thread it opens on a new
  one with the cursor in the composer, so the first key you type is the message's first
  letter, and after a new thread starts `N` opens the next one right away.
- `⌃A` → `|` splits right again, and `⌃A` → `>` / `<` switch pane tabs again: shortcuts on
  a symbol typed with Shift no longer fall through.
- Codex panes show the Codex logo as their icon instead of a filled square.
- A sideways trackpad swipe over the sidebar no longer scrolls the windows and agents
  lists; the gesture stays with macOS Spaces.
- A long agent title in the Agent Dashboard stays on one line and truncates instead of
  wrapping over the line below it.
- `⌘W` and `⌃A` → `X` close only the active pane tab, like the pane header's `×`; the pane
  closes with its last tab. `⌃A` → `Q` still closes the whole pane.
- An agent started by typing it into a terminal (such as `codex` through a shell
  wrapper) and quit with `Ctrl+C` before its first reply no longer stays in the sidebar
  and Agent Dashboard as a working agent; the tab turns back into its terminal once the
  prompt returns.
- Opening an agent from the **Agent Dashboard** unfolds its window group in the sidebar
  when it was collapsed, so the agent's pane row is visible.
- OpenCode 2 panes report `WORKING`, `NEEDS INPUT`, and errors again, notify for
  approvals and questions quoting what is asked, and keep their conversation for
  restart. OpenCode 2 runs every session in one shared background server that never
  saw the pane's launch configuration, so Soprano now reports from OpenCode's terminal
  UI; terminal plugins in your own `cli.json` keep loading.
- An OpenCode 2 automation that names a model starts its own OpenCode server
  (`--standalone`) and uses that model even where an agent sets its own; OpenCode 1.x
  still gets the model without it.
- A Claude Code pane no longer turns READY while it is still working, after Claude Code
  compacts its context mid-turn.
- The editor's line-number gutter no longer paints its right-hand hairline up over the
  toolbar and pane header, where it looked like a vertical line crossing the pane tabs.
- The agents dashboard keeps a long activity line, such as an agent's question, on one
  truncated line under its row instead of wrapping it over the agent's name and status.
  The activity line above the reply field truncates the same way.
- **Find Window** (`⌘F`) now lands on the pane and tab your search matched, switching to
  its window tab when needed, instead of only opening the window; with several matches it
  picks the first. A search that matches the window's own name still keeps its last focus.
- A custom shader in your Ghostty config no longer redraws unchanged terminals on every
  display refresh, reducing unnecessary CPU and GPU work.
- Switching to another app or window now unfocuses its terminal surfaces, stopping
  focus-only rendering and cursor blinking until that window regains keyboard focus.
- Closing a Markdown preview with **×** no longer leaves the editor's eye icon
  or Reload button stuck in its hover state.
- Pressing `Ctrl+C` again while an agent shuts down no longer leaves its pane at a bare
  zsh prompt: the shell the pane falls back to finishes loading your startup files
  (Oh My Zsh, Powerlevel10k, aliases) before `Ctrl+C` takes effect again.
- The **×** in a pane header closes only that pane's active pane tab, so a split
  sibling (and the agent running in it) stays open; closing the last pane tab closes
  the pane.
- `⌃H/J/K/L` now moves to the pane that visually borders the focused one: in a 2×2 grid,
  `⌃L` from the bottom-left pane lands bottom-right instead of top-right. Wrapping at a
  layout edge stays in the same row or column instead of jumping to the opposite corner.
- Claude Code, Codex, and other agents started in a Soprano terminal no longer stay in
  window tabs and the Agent Dashboard after you quit them with `Ctrl+C`, even when
  their merged hooks lack an exit event.
- Restored omp and other agent panes find CLIs installed on the user's shell `PATH`
  instead of failing with “command not found” after reopening Soprano.
- omp started directly in a Soprano terminal appears in window tabs and the Agent
  Dashboard while running, reports notifications, and clears its badge when it exits.
- omp now sends a notification and marks its pane as waiting when it asks you a
  question (its `ask` prompt), showing the question in the banner.
- Scripts and agents in Soprano panes can control other apps with AppleScript
  (`osascript`); macOS now asks for permission instead of silently refusing.
- Quitting an agent with `Ctrl+C` — including one Soprano relaunched when reopening a
  workspace — leaves you in your login shell instead of a "process exited" prompt; the
  tab becomes a plain terminal.
- Window agent indicators stay visible between turns and while waiting for input,
  and sit inside the tab with consistent spacing instead of against its border.
- `y` now copies mouse-selected terminal text, and selecting with the mouse keeps
  copy mode active without jumping to the bottom of scrollback.
- Hiding the window bar no longer stops keyboard input after reopening Soprano,
  and toggling the setting preserves the focused terminal or input field.
- Moving the pointer between split terminals no longer leaves mouse text selection
  stuck as though the button were still held.
- The Agent Dashboard no longer hangs with many agents: an agent retitling its tab
  (busy agents animate a spinner there several times a second) redraws only that
  agent's row instead of rebuilding the whole list, and the list keeps its scroll
  position instead of jumping on every update.
- Soprano no longer keeps a CPU core busy, spinning up the fans, while agents work:
  their spinner titles no longer redraw the window tabs, and the sidebar updates its
  rows in place, so focusing a pane or an agent status change no longer stalls the
  window for tens of milliseconds with many panes open.
- Sidebar rows no longer keep their hover highlight and **×** after the pointer leaves.
  Rows sliding under a resting pointer — holding `⌃` expands collapsed windows, panes
  open and close, the list scrolls — used to stay highlighted, several at once.
- Pane hints reach every pane down to the last window: past 20 panes the last ones take
  two letters, like Vimium. Type `⌃⇧` and the first letter, then the second with or
  without `⌃⇧`; the sidebar narrows to the matching panes and `esc` cancels.
- omp started by hand in a pane whose launched agent had exited (for example after
  quitting a restored session) shows its status in the sidebar and the Agent Dashboard
  again.
- Saving in the editor after another program changed the file asks before overwriting it,
  also once the pane already shows "Changed on disk".
- Clicking an inactive pane tab switches to it again.
- The browser pane loads `host:port` addresses, and its address bar, Back and Forward follow
  single-page apps; `soprano browser fill`/`check` reach React forms, `--pane` is only read
  right after `browser`, and `soprano browser snapshot` never prints password values.
- A bare or unknown `soprano` call (also `soprano --help`) prints usage instead of starting
  a second Soprano.
- Finished Codex commands, MCP calls and file edits stay in the Agent Dashboard timeline.
- Scheduled automations that reuse their agent run the precheck first; loading a saved
  session while runs are open no longer lets a run close or take over your restored tabs;
  a time-zone change moves the next run to the new local time; a timed-out precheck stops
  the commands it started; trusting a folder for Claude Code keeps a symlinked
  `~/.claude.json`; a new automation never takes the id of an entry `settings.json`
  rejected.
- Claude account switching: a switch that fails halfway puts the previous login back
  instead of saving one account's tokens into another, logins with MCP tokens longer than
  4 KB switch, and cancelling a sign-in removes its temporary Keychain item. Re-authenticating
  a signed-out Codex account with the wrong login leaves it signed out.
- `settings.json`: removing the last key keeps the comment after the entry before it, the
  first-run file stays valid with a `\` or `"` prefix key, edits keep reloading after a
  symlinked file is re-pointed, and a folder like `/Users/you2` is no longer saved as `~2`.
- Copy mode ends when the pane is resized or zoomed instead of copying the wrong cells; a
  saved window larger than the current screen is fitted to it; `#rgb` and `#rrggbbaa` agent
  colors work; relative paths in `soprano markdown` and `soprano browser screenshot` use the
  real working directory.
- The command palette and the prefix-key recorder get their `⌃` keys; a shifted symbol is
  no longer accepted as the prefix key; holding Space no longer flips a switch repeatedly;
  adding a project folder keeps your place in Settings; the layout tab strip no longer jumps
  back to the active tab.
- The Explorer filter works at `/`, a folder can't be copied into itself, undoing a folder
  rename keeps it open, side-by-side diffs stay aligned with CR or Unicode line separators,
  and empty added or deleted files say so.
- The shell left after an agent exits gets Ghostty's shell integration (prompt marks and
  working directory) again.

### Security
- Links in agent output in the Agent Dashboard open only `http`, `https`
  and `mailto`; Markdown links to scripts, apps or executables in the Markdown pane reveal
  them in Finder instead of running them.

## [0.6.0] - 2026-07-31

### Added

- The Agent Dashboard now shows the selected agent's live terminal and can reply
  without leaving the dashboard, with **Open**, **Stop**, and **Restart** actions for
  Codex, Claude Code, OpenCode, and custom terminal agents.

## [0.5.0] - 2026-07-30

### Added

- **Settings ▸ General ▸ Appearance** can hide the macOS window bar and its controls,
  letting panes use the full window; the standard bar remains visible by default.

## [0.4.0] - 2026-07-29

### Added

- A live GitHub-flavored Markdown reader, opened from **Open Markdown…**,
  `soprano <file.md>`, or `soprano markdown <file>`, reloads as files change, follows
  local document links, and restores with the workspace without modifying shell
  configuration.

### Changed

- Pane headers now show the focused z-depth as a highlighted `DEPTH n` badge, and the
  status bar spells out the active depth instead of abbreviating it.

### Fixed

- Pane creation in one window is no longer blocked when other windows collectively
  reach 20 panes; each logical window now has its own capacity.

## [0.3.1] - 2026-07-28

### Fixed

- Homebrew and disk-image installations now open successfully instead of crashing while
  loading Soprano's bundled terminal configuration.

## [0.3.0] - 2026-07-27

### Added

- Universal release disk images and a Homebrew cask for
  `brew install --cask frknue/tap/soprano`; until the project has Apple Developer
  membership, macOS requires a one-time **Open Anyway** approval.
- **Settings ▸ General ▸ Notifications**: a *Play a sound* toggle, and a line reporting
  whether macOS is actually allowing banners. When permission has been refused it says so
  and offers **Open System Settings** — macOS only ever prompts once, so an app that has
  been denied cannot ask again and previously just went quiet with no explanation.

- Soprano is now open source under the MIT license. The packaged app carries its own
  `LICENSE` plus Ghostty's in `Soprano.app/Contents/Resources/`.

- Soprano is configured by `~/.config/soprano/settings.json` (honors `XDG_CONFIG_HOME`;
  `SOPRANO_CONFIG` overrides the path). The file is created on first launch, seeded with
  your existing settings, and documents itself in comments. Saving it applies
  immediately — no restart.
- Custom agents: define your own launcher under `agents` — command, args, env, cwd or a
  `launchScript`, color, and a `launchKey` shortcut — or reuse a built-in id to patch
  that profile. Custom agents appear in the sidebar **+** menu and in
  **Settings ▸ Agent Profiles** like built-in ones.
- Rebind any shortcut by action id under `keybindings.bindings` (`"new-browser":
  "cmd+shift+b"`), or set one to `null` to turn it off. **Settings ▸ Keyboard Shortcuts**
  lists every id and marks the ones you changed.
- **Commands ▸ Open settings.json**, an *Open settings.json* command in `⌘P`, and
  Open/Reveal/Reload buttons in **Settings ▸ General**.
- `⌘F` opens a window switcher that searches window titles and nested pane details,
  prioritizing window-title matches.
- Agent Dashboard: monitor live agent states across every logical window, see working,
  input-needed, and error totals, and jump directly to an agent from the sidebar chart
  button, **Commands** menu, or the configurable `⇧⌘D` shortcut; navigate with `J` / `K`
  or the arrow keys, open with `Return`, and close with `Esc`.
- `⌃A ⇧L` jumps to the most recently active logical window and toggles back when pressed
  again.
- Dracula, Solarized Dark, Nord, Tokyo Night, and Atom One Dark themes.

### Changed

- Development, installation, and legacy run scripts now live together under `scripts/`.
- Notifications are **silent by default**. A pane that wants you already shows a banner,
  an unread ring, and a status, and a chime on every finished turn gets old fast. Turn it
  back on in **Settings ▸ General ▸ Notifications** or with `notifications.sound` in
  `settings.json`.
- Notifications now quote what the agent actually said — *Needs input — Drop the legacy
  column? [y/n]* — instead of a fixed phrase like *Approval or input required*. Codex,
  Claude Code, and OpenCode each hand their payload over differently and all three are
  read; when one carries no readable message the previous wording is still used.
- Pane resizing now uses `⌃A H/J/K/L` without Shift; pane-tab cycling moves to
  `⌃A <` / `⌃A >`.
- The settings screen now edits `settings.json` directly rather than a private
  preferences store, preserving your comments and key order, and it reflects edits made
  to the file while it is open.
- **Settings ▸ About** reports the version declared by the packaged bundle instead of a
  hardcoded string, and shows `dev` for unbundled `swift run` launches.

### Fixed

- Collapsed window groups in the sidebar now stay collapsed after Soprano restarts or
  their saved session is reopened.
- Claude Code's *idle prompt* notifications now reach Soprano. The launch-scoped hook
  matched only permission prompts, so an agent that simply finished and sat waiting never
  fired one — the most common reason a pane wants you.
- **Settings ▸ General** no longer discards edits to *Prefix Timeout* and *Resize Step*
  in locales that group digits, where the displayed `1'500` failed to parse and silently
  reverted.
- Rebinding **Command Palette**, **Open Project…**, or **Find Window…** now takes effect:
  their Commands-menu shortcuts follow `settings.json` instead of staying hardcoded.
- Changing the theme now updates open terminals (including their background and ANSI
  palette) and repaints pane backgrounds and pane-header titles.
- Reloading keybindings no longer strands the status bar in `PREFIX`, and no longer
  stops pane-navigation passthrough from tracking closed panes.
- Selecting a pane in the sidebar now reveals it when an expanded inner workspace was
  previously occupying its region.
- Selecting an exact agent tab from a notification or the Agent Dashboard now reveals
  its hidden depth branch before focusing it.
- A maximized pane now stays maximized when moving into or out of its depth workspace.
- Terminal title, working-directory, and browser URL updates no longer rebuild unrelated
  UI, and hidden terminal surfaces pause rendering to reduce multi-pane CPU and GPU use.

## [0.2.0] - 2026-07-25

First entry in this changelog. It summarizes the native Swift + AppKit application as it
stands today, reconstructed from the commit history — earlier work was never tagged or
released.

### Added

- Tiling panes backed by a recursive split tree, with symbolic `⌃A -` / `⌃A |` splits,
  prefix resizing, and `⌃A M` maximize.
- Direct `⌃H/J/K/L` pane navigation that wraps at layout boundaries.
- Logical windows with per-pane tabs, numbered `⌃1`…`⌃9` selection, contextual names, and
  rename and close shortcuts.
- Window depth: any pane can open a private inner workspace on the window's z-axis with
  `⌃A I` / `⌃A O`, keeping sibling panes visible, live, and independent.
- Built-in launchers for Codex (`⌘1`), Claude Code (`⌘2`), and OpenCode (`⌘3`) that
  install lifecycle hooks per launch without changing global agent configuration.
- Pane status reporting — `STARTING`, `WORKING`, `READY`, `NEEDS INPUT`, `ERROR`,
  `STOPPED` — in the pane header, sidebar, and status bar.
- Native macOS notifications for unfocused panes, subtitled `window ▸ pane`, with grouped
  banners, blue unread rings, and click-to-focus.
- Hook templates in `Support/AgentHooks/` so agents started from a shell, alias, or script
  are recognized too.
- libghostty terminal surfaces with full keyboard routing, sided modifier handling, and a
  clipboard confirmation policy for paste.
- Vim-style terminal copy mode (`⌃A [`) with motions, viewport and scrollback jumps,
  character and line selection, and clipboard yank.
- Drag and drop of files, folders, URLs, and macOS screenshot thumbnails into terminals as
  shell-safe paths.
- Terminal zoom controls (`⌘=` / `⌘-` / `⌘0`) and working directory inheritance for new
  panes and windows.
- Nested pane navigation through the `navigate-pane` and `navigation-passthrough` CLI
  subcommands, including tmux boundary handoff scoped to the issuing process, pane, and
  tab.
- Native WebKit browser panes (`⌘B`) with an address bar, back/forward/reload, and local
  development address handling.
- Scriptable browser automation over `"$SOPRANO_BIN" browser`, with interactive snapshots
  that assign ephemeral element refs for use as selectors.
- Sidebar pane list with per-pane git branch, spawn menu, sessions footer, Control-held
  jump hints, an active-location rail, and a resizable width that persists across launches.
- Command palette (`⌘P`), plus a project launcher and search (`⇧⌘P`) over configured
  project directories.
- Workspace persistence with restore on launch, and named sessions (`⇧⌘S`).
- Settings embedded in the main window: General, Keyboard Shortcuts, Agent Profiles, and
  About.
- Gruvbox Dark and Catppuccin Mocha themes.
- Configurable keybindings with a `⌃A` prefix, adjustable prefix timeout, and resize step.
- Packaging workflow: `dev.sh` builds and launches an isolated `com.soprano.dev` bundle,
  `install.sh` installs the release build, and both embed Ghostty's runtime resources.
- Stable local code signing identity, so macOS keeps notification permission across
  rebuilds.
- Application icon.

### Changed

- Rewritten as a native macOS application (Swift + AppKit + libghostty), replacing the
  earlier Tauri/React/Rust prototype.
- Pane selection moved behind the prefix so unmodified alphabetic Control chords stay
  available to the terminal.
- Contributor documentation consolidated into `AGENTS.md`, with `CLAUDE.md` as a symlink.
- README reorganized around evaluating and first-running the app.

### Fixed

- Keyboard focus freezes and command key-equivalent routing, including sided modifier
  release transitions.
- Terminal surfaces destroyed reentrantly, terminal caches keyed by the exact target, and
  PTY process leaks that accumulated with many panes.
- Workspace restore and split resizing, orphan panes pruned on restore, and cold restore
  cache replacement.
- Sibling panes disappearing when entering pane depth, and depth workspaces leaking into
  one another.
- Main window size preserved across settings transitions and screen-aware on first launch.
- Notification authorization requested at launch rather than on first delivery.
- Ghostty runtime resources bundled into the app, so themes and terminal behavior no
  longer depend on the launch environment.

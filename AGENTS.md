# AGENTS.md

This file provides guidance to AI coding assistants working with code in this repository.

## This repository is a fork

`origin` is [mshish/shorthand](https://github.com/mshish/shorthand), a fork of
[cjpais/Handy](https://github.com/cjpais/Handy) (`upstream`), rebranded to Shorthand.

Branch roles:

- **`main`** — the fork's integration branch, where all fork work lives. This is the default
  branch and the one to target.
- **`upstream/main`** — the clean upstream base, used directly as a remote-tracking ref. Merge
  it in to take upstream, and cut topic branches from it (`git checkout -b topic upstream/main`)
  when you need a base with no fork commits. There is deliberately no local mirror branch: one
  only went stale, and the remote-tracking ref already does both jobs.
- **Upstream syncs** merge the latest upstream `v*` tag, not `upstream/main`, so the fork only
  takes released upstream code. The maintainer runs them with the `shorthand-upstream-sync-merge`
  agent workflow, which lives outside this repo (it is not a GitHub Actions workflow).

**We add features here.** The upstream feature freeze governs what
[cjpais/Handy](https://github.com/cjpais/Handy) accepts; it does not govern this fork.

### Keep the diff mergeable

We may offer some of this work upstream later, and we merge from upstream regularly either way.
Both get harder in proportion to how many of upstream's own lines we rewrite. So:

- **Prefer additive changes.** A new file, module, or function costs nothing at merge time. An
  edit inside a function upstream also touches conflicts every release.
- **When you must edit an upstream file, keep it small and local.** Do not reformat, reorder
  imports, rename neighbouring symbols, or "tidy" surrounding code while you are in there — each
  of those turns a clean merge into a manual one, and none of it is the change you came to make.
- **Give fork-only features a boundary.** `--follow-stream` is the model: its own module, its own
  doc ([FOLLOW_STREAM.md](FOLLOW_STREAM.md)), touching shared files at as few
  points as possible. That shape is what makes a feature liftable into a self-contained PR.
- **The Handy → Shorthand rename is a deliberate exception** and already touches upstream lines
  throughout. Do not extend it opportunistically — renaming something upstream did not rename
  adds conflict surface for no gain.
- **The fork's visual identity lives in `src/shorthand/brand/`** and is documented in
  [BRANDING.md](BRANDING.md). It re-declares CSS custom properties upstream already defines
  rather than restyling components, so a restyle upstream still merges cleanly. Change a colour,
  a typeface or a radius there, not in `src/styles/theme.css`.

When a conflict is unavoidable, say so and take it deliberately, rather than reshaping the design
to dodge it.

## Development Commands

**Prerequisites:**

- [Rust](https://rustup.rs/) (latest stable)
- [Bun](https://bun.sh/) package manager

**Core Development:**

```bash
# Install dependencies
bun install

# Run in development mode
bun run tauri dev
# If cmake error on macOS:
CMAKE_POLICY_VERSION_MINIMUM=3.5 bun run tauri dev

# Build for production
bun run tauri build

# Frontend only development
bun run dev        # Start Vite dev server
bun run build      # Build frontend (TypeScript + Vite)
bun run preview    # Preview built frontend
```

**Linting and Formatting (run before committing):**

```bash
bun run lint              # ESLint for frontend
bun run lint:fix          # ESLint with auto-fix
bun run format            # Prettier + cargo fmt
bun run format:check      # Check formatting without changes
bun run format:frontend   # Prettier only
bun run format:backend    # cargo fmt only
```

**Model Setup (Required for Development):**

```bash
mkdir -p src-tauri/resources/models
curl -L -o src-tauri/resources/models/silero-vad-v6.2-F32.gguf https://huggingface.co/handy-computer/silero-vad-v6.2-gguf/resolve/main/silero-vad-v6.2-F32.gguf
```

For detailed platform-specific build setup, see [BUILD.md](BUILD.md).

## Test CI changes locally before pushing

A workflow change costs 20-40 minutes per attempt to test by pushing, and a
failure that only reproduces on a runner is expensive to chase. Run it locally
first with [`act`](https://github.com/nektos/act), which executes the real
workflow files in Docker:

```bash
act push -W .github/workflows/nix-check.yml --privileged -s CACHIX_AUTH_TOKEN=""
```

Only the Linux jobs run — Windows and macOS matrix entries need real runners —
but that covers `test`, `code-quality` and `nix-check`.

**On Windows, run act from inside WSL, not from PowerShell or Git Bash.** The
Windows side has no executable bit to copy into the container, so composite
actions fail with `Permission denied` on their own scripts, which reads as a
broken workflow when nothing is wrong with it. The same applies to any container
you drive by hand against a `D:\` bind mount. [BUILD.md](BUILD.md#running-the-ci-workflows-locally)
has the setup.

Two workflow traps worth knowing before you edit one:

- **A conditional `env:` entry is still set.** `${{ inputs.flag && secrets.KEY || '' }}`
  produces an empty string, not an absent variable, and Tauri treats a present
  `TAURI_SIGNING_PRIVATE_KEY` or `APPLE_CERTIFICATE` as "sign with this" and
  fails the build. Export credentials from a step guarded by `if:`, writing only
  non-empty values to `GITHUB_ENV`.
- **`ubuntu-22.04` cannot build this fork.** `libspa` does not compile against the
  libpipewire headers 22.04 ships, which the system-audio capture needs. Use
  `ubuntu-24.04`; it still produces a `.deb`.

## Architecture Overview

Handy is a cross-platform desktop speech-to-text application built with Tauri 2.x (Rust backend + React/TypeScript frontend).

### Backend Structure (src-tauri/src/)

- `lib.rs` - Main entry point, Tauri setup, manager initialization
- `managers/` - Core business logic:
  - `audio.rs` - Audio recording and device management
  - `model.rs` - Model downloading and management
  - `transcription.rs` - Speech-to-text processing pipeline
  - `history.rs` - Transcription history storage
  - `transcription_jobs.rs` - Background transcription of dropped files and re-transcribed History entries: one job at a time, in chunks that yield to dictation
- `audio_toolkit/` - Low-level audio processing:
  - `audio/` - Recording sink (VAD, levels, live streaming feed), output devices, WAV I/O
  - `vad/` - Voice Activity Detection (Silero VAD)
- `commands/` - Tauri command handlers for frontend communication
- `cli.rs` - CLI argument definitions (clap derive)
- `shortcut.rs` - Global keyboard shortcut handling
- `transcription_hook.rs` - The optional `hooks/transcription` script that rewrites text just before it is pasted
- `language_detection/` - Spoken-language detection for the Auto language setting (a small detector model, run before transcription)
- `settings.rs` - Application settings management
- `notices.rs` - Reports background errors to the user (see [Error notices](#error-notices))
- `overlay.rs` - Recording overlay window (platform-specific)
- `signal_handle.rs` - `send_transcription_input()` reusable function
- `utils.rs` - Platform detection helpers

### Frontend Structure (src/)

- `App.tsx` - Main component with onboarding flow
- `components/` - React UI components:
  - `settings/` - Settings UI
  - `model-selector/` - Model management interface
  - `onboarding/` - First-run experience
  - `overlay/` - Recording overlay UI
  - `update-checker/` - App update notifications
  - `shared/`, `ui/`, `icons/`, `footer/` - Shared components
- `hooks/useSettings.ts` - Settings state management hook
- `stores/settingsStore.ts` - Zustand store for settings
- `bindings.ts` - Auto-generated Tauri type bindings (via tauri-specta)
- `overlay/` - Recording overlay window entry point
- `lib/notices.ts` - Maps each notice code to its text
- `stores/noticeStore.ts` - The one place notices are handled: what's active and what's on screen
- `components/notices/NoticePanel.tsx` - The one place notices are drawn, as a toast or the full list
- `lib/types.ts` - Shared TypeScript type definitions

### Key Architecture Patterns

**Manager Pattern:** Core functionality organized into managers (Audio, Model, Transcription) initialized at startup and managed via Tauri state.

**Command-Event Architecture:** Frontend → Backend via Tauri commands; Backend → Frontend via events.

**Pipeline Processing:** Audio → VAD → Whisper/Parakeet → Text output → Clipboard/Paste

**State Flow:** Zustand → Tauri Command → Rust State → Persistence (tauri-plugin-store)

### Technology Stack

**Core Libraries:**

- `transcribe-cpp` - Local speech recognition (Whisper, Parakeet, Moonshine, SenseVoice, etc.; GGML/GGUF) with GPU acceleration
- `handy-recorder` - Microphone capture: device selection, resampling to 16 kHz, failure detection
- `transcribe-cpp` (Silero VAD v6, CPU-only, in-process) / `earshot` - Voice Activity Detection
- `rdev` - Global keyboard shortcuts
- `rodio` - Audio playback for feedback sounds

### Application Flow

1. **Initialization:** App starts minimized to tray, loads settings, initializes managers
2. **Model Setup:** First-run downloads preferred Whisper model (Small/Medium/Turbo/Large)
3. **Recording:** Global shortcut triggers audio recording with VAD filtering
4. **Processing:** Audio sent to Whisper model for transcription
5. **Output:** Text pasted to active application via system clipboard

### Settings System

Settings are stored using Tauri's store plugin with reactive updates:

- Keyboard shortcuts (configurable, supports push-to-talk)
- Audio devices (microphone/output selection)
- Model preferences (Small/Medium/Turbo/Large Whisper variants)
- Audio feedback and translation options

### Single Instance Architecture

The app enforces single instance behavior — launching when already running brings the settings window to front rather than creating a new process. Remote control flags (`--toggle-transcription`, etc.) work by launching a second instance that sends args to the running instance via `tauri_plugin_single_instance`, then exits. If Handy isn't running, the toggle flags start it and begin recording; `--cancel` does nothing.

## Error notices

`notices::raise` is the one way to report a failure that happens while the user isn't looking at the settings window. Don't add a new event, toast or overlay state for one. A new error should take a few lines and need no new UI.

**Adding a new error:**

1. Add a `NoticeCode` in `src-tauri/src/notices.rs`, with its level in `NoticeCode::level` and its title in `NoticeCode::tray_title`. **Error** means nothing came out, or Handy can't do its job. **Warning** means the user got a result, but not the one they set up.
2. Add the title as `errors.<name>Title` in `src/i18n/locales/en/translation.json` (upstream writes it in Title Case), then add the key to the other locales (`bun run check:translations` fails otherwise). The fork's English is sentence case and uses the app's terms, so also add the sentence-case title to `src/shorthand/english-copy.json` as both `errors.<name>Title` and `tray.<name>Title`; the tray is built from `tray.*`, which the `errors.*` override does not reach. A code that exists only in the fork puts both keys in `src/shorthand/locales/en.json` instead of upstream's catalogue. The `Title` suffix is what makes `build.rs` give the tray `strings.<name>_title`. A dictation title has to fit the overlay pill, at most 215px of 12px text.
3. Map the code to its title and optional explanation in `NOTICE_DISPLAY` in `src/lib/notices.ts`. TypeScript won't compile until you do.
4. Call `notices::raise` where the failure happens, and regenerate `bindings.ts` by running the app in debug:

```rust
notices::raise(
    app,
    Notice::new(NoticeCode::PasteFailed, NoticeSource::Dictation),
);
```

**Rules:**

- Rust sends codes, never display strings. Use `with_detail` for what only Rust knows, such as a model name or a raw error.
- Handy keeps one notice per `NoticeSource`, and a newer one replaces it. A notice ends when its source next succeeds or when the user dismisses it in the footer. When a source next succeeds, call `notices::clear` before raising anything about that session, or the clear wipes the session's own notice.
- A message from the frontend goes through `notify` in `stores/noticeStore.ts`, the app's only toast. Without a `key` it's a click's result and ends with its pop-up, such as a failed copy. With one it stays in the footer until dismissed or cleared, such as a file Handy can't read. It's text the frontend already translated, so it needs no `NoticeCode`, and it doesn't show in the tray.
- A dictation notice replaces the overlay, so call `raise` instead of hiding the overlay. If a newer session owns the overlay by then, call `raise_without_overlay`.
- A raised notice pops up in the window as a toast. Its X dismisses the notice; otherwise the toast times out and the notice stays in the tray and footer, where the user can bring it back up. During onboarding it pops up below the top bar, and the footer lists it once onboarding ends. Only dictation notices show on the overlay.

## Internationalization (i18n)

All user-facing strings must use i18next translations. ESLint enforces this (no hardcoded strings in JSX).

**Adding new text:**

Which file depends on what kind of string it is.

- **A string upstream also has** — leave upstream's alone. Its translations
  already exist in 23 languages, and a fork override replaces them all with
  English. Run `bun scripts/audit-fork-strings.ts` if unsure.
- **An English capitalisation preference** — `src/shorthand/english-copy.json`.
  Applies to English only; sentence case is an English convention.
- **A genuinely fork-only string** — `src/shorthand/locales/en.json`. See
  [`src/shorthand/locales/README.md`](src/shorthand/locales/README.md). Never
  `src/i18n/locales/` directly — `bun run check:locale-drift` fails the build
  if a fork-only key ends up there, which happened once, silently, for 32
  keys across all 24 locales, before that gate existed.
- **A string being contributed upstream** —
  `src/i18n/locales/en/translation.json`, per
  [CONTRIBUTING_TRANSLATIONS.md](CONTRIBUTING_TRANSLATIONS.md).

Then use it: `const { t } = useTranslation(); t('key.path')`

Gates: `bun run check:translations` (upstream's catalogues),
`bun run check:locale-drift` (fork content must not be among them),
`bun run check:fork-translations` (the fork's own catalogues),
`bun run check:branding` (the rename).

**File structure:**

```
src/i18n/
├── index.ts           # i18n setup
├── languages.ts       # Language metadata
└── locales/
    ├── en/translation.json  # English (source)
    ├── de/, es/, fr/, ja/, ru/, zh/, ...
    └── ...

src/shorthand/
├── locales/
│   ├── README.md      # how to add a fork-only translation
│   ├── en.json        # English (source), flat dotted keys
│   └── de.json, ...   # one file per translated locale — optional, falls back to English
└── english-copy.json  # English-only casing preferences, never merged elsewhere
```

For translation contribution guidelines, see [CONTRIBUTING_TRANSLATIONS.md](CONTRIBUTING_TRANSLATIONS.md).

## Code Style

**Rust:**

- Run `cargo fmt` and `cargo clippy` before committing
- Handle errors explicitly (avoid unwrap in production)
- Use descriptive names, add doc comments for public APIs

**TypeScript/React:**

- Strict TypeScript, avoid `any` types
- Functional components with hooks
- Tailwind CSS for styling
- Path aliases: `@/` → `./src/`

## CLI Parameters

Handy supports command-line parameters on all platforms for integration with scripts, window managers, and autostart configurations.

**Implementation:** `cli.rs` (definitions), `main.rs` (parsing), `lib.rs` (applying), `signal_handle.rs` (shared logic)

| Flag                      | Description                                                                                                                                                                                                      |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--toggle-transcription`  | Toggle recording on/off; starts it if Handy isn't running                                                                                                                                                        |
| `--toggle-post-process`   | Toggle recording with post-processing on/off                                                                                                                                                                     |
| `--cancel`                | Cancel the current operation on a running instance                                                                                                                                                               |
| `--toggle-assisted-notes` | Toggle an Assisted Notes capture on/off on a running instance (refused, with a warning and the settings window raised, while the mode is disabled)                                                               |
| `--start-assisted-notes`  | Start an Assisted Notes capture on a running instance. Idempotent: a no-op if that capture is already running; refused (`--follow-stream` reports why) if a different capture is running or the mode is disabled |
| `--stop-assisted-notes`   | Stop an Assisted Notes capture on a running instance. Idempotent: a no-op if that capture is not the one currently running                                                                                       |
| `--start-transcription`   | Start a Meeting capture on a running instance. Idempotent: a no-op if that capture is already running; refused (`--follow-stream` reports why) if a different capture is running                                 |
| `--stop-transcription`    | Stop a Meeting capture on a running instance. Idempotent: a no-op if that capture is not the one currently running                                                                                               |
| `--follow-stream [MODE]`  | Follow live transcript events: `json`, `delta`, or `text`                                                                                                                                                        |
| `--start-hidden`          | Launch without showing the main window (honored even with `--no-tray`)                                                                                                                                           |
| `--no-tray`               | Launch without system tray (closing the window quits; on macOS Handy stays in the Dock)                                                                                                                          |
| `--debug`                 | Enable debug mode with verbose (Trace) logging                                                                                                                                                                   |

**Key design decisions:**

- CLI flags are runtime-only overrides — they do NOT modify persisted settings
- `--no-tray` and `--start-hidden` act like the tray and Start Hidden settings for one run; see [Window and tray behavior](#window-and-tray-behavior)
- Remote control flags work via `tauri_plugin_single_instance`: second instance sends args, then exits
- `--follow-stream` is a fork-only feature whose follower attaches over a per-user local socket rather than `tauri_plugin_single_instance`. Transcript publication is on by default for Meetings and Assisted notes, off for Dictation; see [FOLLOW_STREAM.md](FOLLOW_STREAM.md).
- `send_transcription_input()` in `signal_handle.rs` is shared between signal handlers and CLI

## Window and tray behavior

Closing the main window never quits while Handy has somewhere to live; where that is depends only on whether the tray is on (`tray::tray_enabled`: the setting, and no `--no-tray`). Start Hidden means "launch as if the window had been closed" (`tray::starts_hidden`).

| Tray | macOS                                         | Windows / Linux                                                           |
| ---- | --------------------------------------------- | ------------------------------------------------------------------------- |
| On   | Menu bar only, no Dock icon                   | Tray                                                                      |
| Off  | Dock icon (reopens the window); never neither | Nowhere: closing the window quits; Start Hidden is greyed out and ignored |

- No setting is overridden at runtime: the Start Hidden setting applies wherever Handy has somewhere to live. Only permission onboarding forces the window open.
- `--start-hidden` is always honored, so `--start-hidden --no-tray` on Windows/Linux is an intentional headless launch; launching Handy again opens the window.
- With Start Hidden greyed out, the settings page shows it off but keeps the saved value for when the tray returns.
- History: #903 forced the window open with the tray off and dropped quit-on-close (#667); this caused #2355, #1005 and #1932.

## Debug Mode

Access debug features: `Cmd+Shift+D` (macOS) or `Ctrl+Shift+D` (Windows/Linux)

## Platform Notes

- **macOS**: Metal acceleration, accessibility permissions required for keyboard shortcuts
- **Windows**: Vulkan acceleration, code signing. Implicit Vulkan layers (overlays, capture hooks) are disabled for the Handy process via `VK_LOADER_LAYERS_DISABLE=~implicit~` set in `main.rs`; opt out with `HANDY_KEEP_VULKAN_IMPLICIT_LAYERS=1` or by setting `VK_LOADER_LAYERS_DISABLE` yourself
- **Linux**: Vulkan, limited Wayland support, overlay uses GTK layer shell (disable with `HANDY_NO_GTK_LAYER_SHELL=1`)
- **Nix/NixOS**: the Nix package sets `HANDY_DISABLE_UPDATER=1` to force-disable the self-updater at runtime without touching the persisted setting (self-update can't work against an immutable `/nix/store`)

## Troubleshooting

See the [Troubleshooting](README.md#troubleshooting) section in README.md.

## GitHub workflow for AI coding assistants

**These rules govern anything aimed at [cjpais/Handy](https://github.com/cjpais/Handy) — the
`upstream` remote.** Work that stays in this fork (branches and PRs on `origin`, i.e.
mshish/shorthand) is ordinary development: conventional commits, no template, no Discussions
thread, no feature-freeze exemption needed. See [This repository is a fork](#this-repository-is-a-fork).

The distinction matters because the templates below ask for community feedback and human-written
disclosures that make no sense for a single-maintainer fork, and because upstream's feature freeze
is not our constraint.

**MANDATORY when targeting upstream. Before opening any PR, issue, or discussion there: you MUST read the relevant template file and follow it strictly.** That includes sections that look "ceremonial" — checklists, AI Assistance disclosures, "Human Written Description". A generic Summary/Test-plan layout is not acceptable.

- **Opening a PR:** Read [`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md). Every section listed there is mandatory. If a section requires a human-written paragraph (e.g. "Human Written Description"), leave a clear TODO placeholder and ask the human contributor to fill it in — do not invent their voice.
- **Opening an issue:** Read [`.github/ISSUE_TEMPLATE/`](.github/ISSUE_TEMPLATE/). Blank issues are disabled; pick the right template (`bug_report.md` for bugs). Feature requests do not belong in issues — they go to [Discussions](https://github.com/cjpais/Handy/discussions) (see `.github/ISSUE_TEMPLATE/config.yml`).
- **Proposing a feature:** upstream is under a feature freeze. New features require community support gathered in [Discussions](https://github.com/cjpais/Handy/discussions) before any PR is opened there — see the PR template's "Community Feedback" section. This does not restrict features in the fork.
- **Translations:** Follow [CONTRIBUTING_TRANSLATIONS.md](CONTRIBUTING_TRANSLATIONS.md).
- **Full contributor workflow:** [CONTRIBUTING.md](CONTRIBUTING.md).

**Commits:** Use conventional commit prefixes (`feat:`, `fix:`, `docs:`, `refactor:`, `chore:`). Focus the message on _why_, not _what_.

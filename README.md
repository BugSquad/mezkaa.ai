# Mezkaa

Mezkaa is a desktop app that runs AI coding engines unattended. It takes
approved tickets and turns them into reviewed code on per-feature branches,
delivered as pull requests. The engines are Claude Code, Codex CLI and
Antigravity CLI.

Mezkaa does the deterministic work itself: it creates the branches and
worktrees, runs your build and test commands, decides when a ticket is done,
and does every push and PR. The engines only write and review code. An
AI Orchestrator plans which tickets run and which engine takes each role.

It is a Tauri 2 app: a Rust core in `src-tauri/` and a React 19 + TypeScript
UI in `src/`.

## What is in the app

- **Board.** Tickets as Markdown files in each project's `.mezkaa/` folder,
  or imported once from Trello. You approve tickets here and start runs.
- **Roadmap.** Generates a roadmap for an existing project, with rival
  research, and writes feature tickets that you approve onto the Board.
- **Chat with Mohawer.** A read-only assistant that knows the project's
  state. It can move, create and edit tickets, each change shown and
  undoable, and it can turn an idea into a new project.
- **Pull requests.** Each feature's PR with its description, merge order and
  review feedback, which you can send back as a new round of work.
- **Telegram alerts.** Optional. Tells your phone what needs you and lets you
  answer a parked ticket or start a stopped run again.

## Prerequisites

- [Rust](https://rustup.rs) (stable) and, on macOS, the Xcode Command Line
  Tools.
- Node.js 18+ and npm.
- `git` and the GitHub CLI `gh`, signed in, for pull requests.
- At least one engine CLI, signed in: `claude`, `codex` or `agy`. With more
  than one, the reviewing engine differs from the authoring one.
- A Telegram bot is optional, and only for alerts.

The in-app pre-flight check in Settings reports which tools it finds.

## Develop

```sh
npm install
npm run tauri dev      # Rust core + Vite, hot reload
```

The first run compiles the Rust crates and takes a few minutes.

On macOS, `.cargo/config.toml` runs `tools/dev-sign/run.sh`, which signs the
dev app with a local self-signed "Mezkaa Dev" code-signing certificate if
present, so Keychain "Always Allow" survives rebuilds. Without it the app
still starts unsigned. Set `MEZKAA_DEV_SIGN_IDENTITY` to use another name.

## Test

All four must pass:

```sh
cargo test --manifest-path src-tauri/Cargo.toml
npm test                                            # Vitest
npm run build                                       # typecheck + Vite build
python3 -m unittest discover -s tools/uitest/tests  # UI-test script tests
```

`cargo check --manifest-path src-tauri/Cargo.toml` is a faster type-check.

## Build

```sh
npm run tauri build    # local unsigned bundle in src-tauri/target/release/bundle
```

## Notes

- `time` is pinned to `0.3.51` in `Cargo.lock`: Tauri 2.11's `cookie 0.18.1`
  does not compile against `time 0.3.52`. Do not run a blanket `cargo update`;
  update specific crates one at a time.
- If `@tauri-apps/cli` fails with "Cannot find native binding" or
  `ERR_DLOPEN_FAILED`, the native binary is corrupt. Run
  `rm -rf node_modules package-lock.json && npm install`.
- An app launched outside a terminal may not inherit your shell's PATH. Mezkaa
  probes a login shell for it; if a tool reads as missing, check PATH first.

## Project layout

```
src/                React UI: shell, Board, Roadmap, Chat, Pull requests,
                    Notifications, Timeline, Settings
src-tauri/          Rust core
  src/              commands (lib.rs), run engine, build pipeline, delivery,
                    roadmap, chat, Telegram, state (config, SQLite, keychain)
  prompts/          prompt texts for the Orchestrator, roadmap and Mohawer
  templates/        the ticket template
tools/              dev signing and the UI-test scripts
```

Per project, each component keeps a `.mezkaa/` folder with its config,
tickets, features and worktrees.

## License

Mezkaa is licensed under the GNU Affero General Public License, version 3
only (AGPL-3.0-only). See `LICENSE`, and `NOTICE` for the additional terms.

Every copy and every work based on it must keep this line visible in its
user interface and in its README:

> Based on Mezkaa by BugSquad — https://github.com/BugSquad/mezkaa.ai

The name "Mezkaa" and its logo are trademarks of BugSquad, and this license
does not grant them. See `TRADEMARKS.md`.

Contributions are accepted under the contributor license agreement: see
`CONTRIBUTING.md` and `CLA.md`.

The Mezkaa app in this repository is free. BugSquad may offer paid features separately.

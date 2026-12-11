# Contributing to Mezkaa

Thank you for helping. This page tells you how to run the app, how the code is laid out, what to check before a pull request, and what you agree to when you contribute.

## Set up

```sh
npm install
npm run tauri dev
```

Rust needs `. "$HOME/.cargo/env"` when `cargo` is not on your PATH. The first run compiles the Rust crates and takes a few minutes. The full prerequisites are in [Install](manual/01-install.md).

## Project layout

```
src/                React UI: shell, Board, Roadmap, Chat, Pull requests,
                    Notifications, Timeline, Settings
src-tauri/          Rust core
  src/              commands (lib.rs), run engine, build pipeline, delivery,
                    roadmap, chat, Telegram, state (config, SQLite, keychain)
  prompts/          prompt texts for the Orchestrator, roadmap and Mohawer
  templates/        the ticket template
tools/              dev signing, the UI-test scripts, the screenshot tool
manual/             the user manual and its images
```

Per project, each component keeps a `.mezkaa/` folder with its config, tickets, features and worktrees.

## How the core and the UI talk

The Rust core exposes Tauri commands: functions marked `#[tauri::command]` in `src-tauri/src/lib.rs`. The UI calls them with `invoke("name", args)` from `@tauri-apps/api/core`. The UI has no system access of its own.

Each Rust file in `src-tauri/src/` opens with a comment that states its job and its boundaries. Read it before you change the file.

## The green bar

All five must pass before you open a pull request:

```sh
cargo test --manifest-path src-tauri/Cargo.toml
npm test                                                # Vitest
npm run build                                           # typecheck + Vite build
python3 -m unittest discover -s tools/uitest/tests      # UI-test script tests
python3 -m unittest discover -s tools/screenshots/tests # screenshot tool tests
```

`cargo check --manifest-path src-tauri/Cargo.toml` is a faster type-check.

## Build notes

- `time` is pinned to `0.3.51` in `Cargo.lock`: Tauri 2.11's `cookie 0.18.1` does not compile against `time 0.3.52`. Do not run a blanket `cargo update`. Update specific crates one at a time.
- If `@tauri-apps/cli` fails with "Cannot find native binding" or `ERR_DLOPEN_FAILED`, the native binary is corrupt. Run `rm -rf node_modules package-lock.json && npm install`.
- An app launched outside a terminal may not inherit your shell's PATH. Mezkaa probes a login shell for it. If a tool reads as missing, check PATH first.
- On macOS, `.cargo/config.toml` runs `tools/dev-sign/run.sh`, which signs the dev app with a local self-signed "Mezkaa Dev" code-signing certificate if you have one, so Keychain "Always Allow" survives rebuilds. Without it the app still starts unsigned. Set `MEZKAA_DEV_SIGN_IDENTITY` to use another name.
- `npm run tauri build` makes a local unsigned bundle in `src-tauri/target/release/bundle`.

## The UI test copy

The UI test copy is a second build of the app, made for driving by script.

- It is a debug build with the Cargo feature `uitest`, built into `src-tauri/target/uitest`. It runs under its own identifier, `com.bugsquad.mezkaa.uitest`, with its own data folder and keychain name.
- It refuses every engine run except a chat turn and the Settings sign-in test, and it starts no Antigravity prompt run at all (a chat turn included). It also refuses tool installs, GitHub and Telegram.
- `python3 tools/uitest/env.py build|fixture|start|add-project|stop|cleanup` sets it up and tears it down. `build`, `fixture`, `start`, `stop` and `cleanup` run outside a command sandbox.
- `python3 tools/uitest/ui.py <command>` drives the running copy.

A new command that starts an engine run or installs software must refuse in the test copy too.

## Screenshots in the manual

The images in `manual/images/` are listed in `tools/screenshots/shots.json`. A maintainer re-shoots them with `python3 tools/screenshots/capture.py`, from a saved demo state. Then `python3 tools/screenshots/compress.py` shrinks them before the commit; it needs `pngquant` and `oxipng` (`brew install pngquant oxipng`). Shots marked `hand` in `shots.json` are taken by hand, and `capture.py --list-hand` says how.

If you change a screen, list the affected image names from `tools/screenshots/shots.json` in your pull request. Do not add screenshots yourself.

## Pull requests

- Open them against `main`.
- Add or update tests for what you change.
- Keep each pull request to one change.

## The contributor license agreement (CLA)

In plain words, when you contribute:

- You keep your copyright. You do not hand it over.
- You grant BugSquad a license to use your contribution, including to
  distribute it under other terms. That covers BugSquad's paid editions.
- Your contribution to this repository stays available under the AGPL.

The full text is in `CLA.md`. CLA Assistant asks you to sign once, on your
first pull request. We cannot merge before that.

## What stays free

The Mezkaa app in this repository stays free under the AGPL-3.0-only. Paid
features, if BugSquad offers them, are separate and live outside this
repository.

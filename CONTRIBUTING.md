# Contributing to Mezkaa

Thank you for helping. This page tells you how to run the app, what to check
before a pull request, and what you agree to when you contribute.

## Set up

```sh
npm install
npm run tauri dev
```

Rust needs `. "$HOME/.cargo/env"` when `cargo` is not on your PATH.

## The green bar

All four must pass before you open a pull request:

```sh
cargo test --manifest-path src-tauri/Cargo.toml
npm test
npm run build
python3 -m unittest discover -s tools/uitest/tests
```

## Pull requests

- Open them against `main`.
- Add or update tests for what you change.
- Keep each pull request to one change.
- Each file in `src-tauri/src/` opens with a comment that states its job and
  its boundaries. Read it before you change the file.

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

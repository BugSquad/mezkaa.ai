# Install

This page gets Mezkaa running on your Mac, from a clone of the repository to the first screen. It also shows the two checks in Settings that tell you whether your tools and your engines are ready. When you finish, you can open the app and know which tools it found.

## Prerequisites

Install these first:

- **Rust** (stable) and, on macOS, the **Xcode Command Line Tools**. Get Rust from [rustup.rs](https://rustup.rs).
- **Node.js 18 or newer** and npm. npm comes with Node.js.
- **git**.
- **The GitHub CLI, `gh`**, signed in. Mezkaa uses it to open pull requests.
- **At least one engine CLI**, signed in: `claude` (Claude Code), `codex` (Codex CLI) or `agy` (Antigravity CLI). With more than one engine, a different engine reviews the code than the one that wrote it. See [Concepts](02-concepts.md#reviewer-and-author-differ).

A Telegram bot is optional. You only need it for phone alerts.

## Build and run

Clone the repository, then run these two commands from its folder:

```sh
npm install
npm run tauri dev
```

The first run compiles the Rust crates, which takes a few minutes. Later runs are much faster. The app starts when the build ends, and it reloads when you change the code.

If `cargo` is not found, run `. "$HOME/.cargo/env"` in the same terminal first.

## Build a bundle

To make an app you can start without the dev command, run:

```sh
npm run tauri build
```

This makes a local bundle in `src-tauri/target/release/bundle`. The bundle is not signed.

## Optional: dev signing

On macOS, when you run `npm run tauri dev`, a small script signs the dev app with a self-signed code-signing certificate named "Mezkaa Dev", if you have created one in your Keychain. A signed app keeps your Keychain "Always Allow" choice across rebuilds, so macOS does not ask for your password after every build. Without the certificate the app still starts, unsigned. To use a certificate with another name, set `MEZKAA_DEV_SIGN_IDENTITY` to that name.

## First launch

Mezkaa opens on **Chat** every time you start it. The sidebar on the left lists the screens: **Chat**, **Board**, **Roadmap**, **Timeline** and **Pull requests**. **Settings** is at the bottom of the sidebar.

![The Chat screen, with a project chat open](images/01-install-first-launch.png)

With no project yet, the screens are mostly empty. You add a project in [Create a project](03-create-project.md). Before that, check your machine.

## Machine check

The **Machine check** lists the tools Mezkaa drives, and whether it can find them.

1. In the sidebar, click **Settings**. It opens on **General**, the settings that apply to every project.
2. Scroll to **Machine check**.
3. Click **Run preflight check**.

![The Machine check table in Settings](images/01-install-machine-check.png)

The table has one row per tool, with these columns: **Tool**, **Category**, **Status**, **Version** and **Action**. A tool is either **found** or **missing**.

- Rows in the `required` category are Git, Node.js, npm and Rust (cargo). Mezkaa needs all four.
- Rows in the `engine` category are Claude Code, Codex CLI and Antigravity CLI. You need at least one.
- Other categories list optional extras that you can ignore for your first run.

For a missing tool, the **Action** column shows **Install** when Mezkaa has a recipe for it. Click it and confirm to run the install. A found tool shows **Upgrade** when Mezkaa has an upgrade recipe for it. Where there is no recipe, as for Antigravity CLI, the column links to the tool's own install page.

Mezkaa looks for tools on your login shell's PATH, because an app launched outside a terminal may not inherit your shell's PATH. If a tool you installed reads as missing, check your PATH first.

The Machine check does not list `gh`. Before a run, a pre-flight check also looks for `git` and `gh`, and it stops the run if one is missing.

## Engine sign-in

A found engine can still be signed out. **Engine sign-in** tests each installed engine with a real, tiny call, so a signed-out engine shows up here and not in the middle of a run.

1. In **Settings** > **General**, scroll to **Engine sign-in**.
2. Click **Test engine auth**.

![The Engine sign-in section](images/01-install-engine-sign-in.png)

After the test, the table shows one row per engine with its **Status** (`ok` when it can run) and a **Detail** line. Fix any engine that is not `ok` by signing in to its CLI in a terminal, then test again.

Next: [Concepts](02-concepts.md).

# Troubleshooting

This page lists what to check when something does not work, starting with what Mezkaa shows you. It also covers the two build faults that can stop you on a first install. When you finish it, you can tell a missing tool from a signed-out engine, read a refused start, and find where Mezkaa keeps its traces.

## A tool reads as missing

A tool you installed shows as **missing** in **Machine check**, or a start is refused with `<tool> not found on the login shell PATH`.

An app that you open from the Finder or the Dock does not get your terminal's PATH. Mezkaa asks your login shell for its PATH once, and looks there. It also looks in these folders: `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin` and `~/.local/bin`. A tool that only your shell's start-up file puts on the PATH, such as one from a version manager, can still be missed if that file prints text or takes more than three seconds.

1. Open a terminal and run `which <tool>`. If it prints nothing, the tool is not installed. Install it, or click **Install** in **Machine check**.
2. If it prints a path, check that the path is on the PATH of your login shell. Put it in the start-up file your shell reads for a login shell, for example `~/.zprofile` for zsh.
3. Quit Mezkaa and open it again. It learns the PATH once, at the first use.
4. In **Settings** > **General** > **Machine check**, click **Run preflight check**.

Mezkaa does not list `gh` in **Machine check**. Before a run, a pre-flight check looks for `git` and `gh`, and stops the run when one is missing. Install the missing tool in the same way.

## An engine is not signed in

A run does not start, or an engine shows `Every engine needs a login` in Notifications.

1. In **Settings** > **General**, scroll to **Engine sign-in** and click **Test engine auth**. Each installed engine gets a real, tiny call, so a signed-out engine shows here.
2. For an engine whose **Status** is not `ok`, sign in to its command-line tool in a terminal. Then test again. See [Install](01-install.md#engine-sign-in).

Mezkaa leaves a signed-out engine out of the default choice for a role.

Antigravity has one more check. Mezkaa tests that it keeps to its rules for each version, and refuses to run it while the test has failed or has not run. Open **Settings** > **General** > **Antigravity** and click **Check again** (the first time, **Run safety check**). It can take several minutes. See [Settings — General](04-settings-general.md#antigravity). A refusal may tell you to look under **Engine sign-in**. The button is in the **Antigravity** section.

## A start is refused

When Mezkaa cannot start a run, it shows a red line under the strip. It reads `Run didn't start:` and the first reason. When there is more, **(2 more)** shows the rest. Read the line before anything else. It names the cause.

Common reasons:

- Nothing is in **Ready**. Approve a ticket, see [Tickets and the Board](06-tickets-board.md#approve-a-ticket).
- A ticket depends on one that is not finished and not in the run. Merge its pull request first, or include it.
- A tool is missing. See above.
- An engine is signed out, or Antigravity failed its check. See above.
- Another project has a run. One project runs at a time.

Fix the cause and press **▶ Run** again. [Runs](07-runs.md#when-a-start-is-refused) describes the line. When the phone answered a ticket and the start was refused, the bot says so and offers **Try again**. See [Telegram](11-telegram.md#answer-a-parked-ticket).

## A run stopped because of a limit

The strip reads `Stopped by you` after your own stop. After a limit it shows a notice instead.

- A run that reached its **Run time** starts nothing new, lets the working tickets finish, and stops. The notice is titled `Mezkaa stopped: time limit reached`. Click **Start again** on it, or raise the limit in **Settings** > **General** > **Limits**.
- A ticket that used its time parks with `story time limit (120 min) reached`. The 120 minutes is the default. Raise the time per story under **Limits**, then set the ticket back to **Ready**.
- A ticket that used its fix rounds parks with `review/checks still failing after N fix rounds` (6 by default).
- An engine that is out of usage waits for its window to reset, and the run goes on with the others. The strip says `<engine> waits for its usage limit until 14:30`.

See [Runs](07-runs.md#limits-stops).

## A ticket is parked

A parked ticket is in the **Needs you** column, and the strip shows `n needs you`. Click it to open the notice. The detail says what happened, what Mezkaa tried and what to do.

1. Read the reason and **What to do**. Open the report with **Open report** when there is one.
2. Fix the cause when it is yours, for example a check that fails, a ticket text that is unclear, or a path the worker could not write to.
3. Answer in the app, or from your phone. Click **Try again**, **Use <engine> instead** or **Allow once**. See [Runs](07-runs.md#answer-a-parked-ticket).

A ticket that parks with `the worktree holds .codex/config.toml, which Codex would load; review it by hand` needs your eyes. Mezkaa will not start Codex in a worktree that holds a project-level Codex config. Review that file, remove it from the worktree if it is not wanted, and set the ticket back to **Ready**.

## Telegram does not answer

See the table of red lines in [Telegram](11-telegram.md#turn-alerts-on-or-off). The bot works only while Mezkaa is open. A message the bot read more than two minutes late is not acted on.

## `@tauri-apps/cli` reports `Cannot find native binding`

This is for people who build Mezkaa from source. `npm run tauri dev` or `npm run tauri build` fails with `Cannot find native binding` or `ERR_DLOPEN_FAILED`. The platform's `.node` file is corrupt, for example after an interrupted install. Reinstall:

```sh
rm -rf node_modules package-lock.json && npm install
```

## `cargo update` breaks the build

Do not run a blanket `cargo update`. Tauri 2.11's `cookie 0.18.1` fails to compile against `time 0.3.52`, so `time` is pinned to `0.3.51` in `Cargo.lock`. Update one crate at a time with `cargo update -p <crate>`.

## Where the logs are

Mezkaa has no log file of its own. What it keeps is these:

- **The run's history.** Click **Timeline** in the sidebar. **Events** is the history of each run, and **Agents** shows the engines' output as it streams, since Mezkaa opened. See [Runs](07-runs.md#the-timeline). Mezkaa stores the same history in a `.mezkaa/timeline/` folder in the project's first component. It keeps that folder out of git.
- **Reports.** A stop, a park, a failed pull request and the end of a run write a Markdown report. **Open report** shows it.
- **Lines in the terminal.** The app prints diagnostic lines that start with `[mezkaa]` to its standard error. Run Mezkaa from a terminal, for example with `npm run tauri dev`, to see them. A failure's detail, such as a path or stderr, goes only there.
- **The app's data folder.** On a Mac it is `~/Library/Application Support/com.bugsquad.mezkaa`. It holds the database `mezkaa.db` and folders that Mezkaa makes for its own work.

The bot token is in your Keychain, not in any of these.

Next: [Mezkaa manual](README.md).

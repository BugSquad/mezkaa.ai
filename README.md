<p align="center">
  <img src="src-tauri/icons/icon.png" alt="Mezkaa logo" width="128" height="128">
</p>

# Mezkaa

Mezkaa turns approved tickets into reviewed pull requests, using AI coding engines that run unattended on your machine.

![Mezkaa working through a project's tickets](manual/images/07-runs-in-progress.png)

## What it does

Mezkaa is a desktop app. It takes the tickets you approve and runs AI coding engines on them: Claude Code, Codex CLI and Antigravity CLI.
Mezkaa does the deterministic work itself. It creates the branches and worktrees, runs your build and test commands, decides when a ticket is done, and does every push and pull request.
The engines only write and review code. An AI [Orchestrator](manual/02-concepts.md#roles) plans which tickets run and which engine takes each role.
You approve the tickets first, and you test the pull requests at the end.

## A tour

### Chat

![Mohawer answering a question about the project](manual/images/10-chat-mohawer-answer.png)

Ask [Mohawer](manual/02-concepts.md#roles), a read-only assistant, about your project. It can move, create and edit tickets, each change shown and undoable, and it can turn an idea into a new project.

### Board

![The Board with its columns of tickets](manual/images/06-tickets-board-board.png)

Tickets are Markdown files in each project's `.mezkaa/` folder, or imported once from Trello. You approve them here and start runs.

### Roadmap

![The Roadmap board with proposed features](manual/images/09-roadmap-board.png)

Mezkaa proposes features for an existing project, with rival research, and writes their tickets. You approve what goes onto the Board.

### Timeline

![The Timeline listing the events of a run](manual/images/07-runs-timeline-events.png)

Follow each run as it happens. Every step, review and park is a row, and what needs you is marked.

### Pull requests

![The Pull requests list](manual/images/08-pull-requests-list.png)

Each feature arrives as a pull request with a description and a merge order. You can send review feedback back as a new round of work.

## Quick start

You need:

- Rust (stable) and, on macOS, the Xcode Command Line Tools.
- Node.js 18 or newer and npm.
- `git`.
- The GitHub CLI `gh`, signed in.
- At least one engine CLI, signed in: `claude`, `codex` or `agy`.

Then, from a clone of this repository:

```sh
npm install
npm run tauri dev
```

The first run compiles the Rust crates and takes a few minutes. The steps in full are in [Install](manual/01-install.md).

## Read the manual

1. [Install](manual/01-install.md)
2. [Concepts](manual/02-concepts.md)
3. [Create a project](manual/03-create-project.md)
4. [Settings — General](manual/04-settings-general.md)
5. [Settings — Project](manual/05-settings-project.md)
6. [Tickets and the Board](manual/06-tickets-board.md)
7. [Runs](manual/07-runs.md)
8. [Pull requests](manual/08-pull-requests.md)
9. [Roadmap](manual/09-roadmap.md)
10. [Chat with Mohawer](manual/10-chat-mohawer.md)
11. [Telegram](manual/11-telegram.md)
12. [Troubleshooting](manual/12-troubleshooting.md)

## Contributing

Open pull requests against `main`, with tests for what you change.
Run the green bar before you open one: the five commands are listed in the contributing guide.
You sign a contributor license agreement once. See [CONTRIBUTING.md](CONTRIBUTING.md).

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

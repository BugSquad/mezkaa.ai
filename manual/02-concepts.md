# Concepts

This page explains the words the rest of the manual uses: how work flows through Mezkaa, who does what, and where things are stored. Read it once before you create a project.

## The flow

Work moves from a ticket to a pull request in six steps.

```mermaid
flowchart LR
    T[Ticket] --> A[Approve]
    A --> R[Run]
    R --> C[Checks]
    C --> V[Review]
    V --> P[Pull request]
```

- **Ticket.** A piece of work, written as a Markdown file. Each ticket has an id such as `TIDE-12`, where `TIDE` is the project's key.
- **Approve.** You decide which tickets are ready. Nothing runs until you do.
- **Run.** An engine writes the code for each ready ticket on its own branch.
- **Checks.** Mezkaa runs the project's own build and test commands on the result.
- **Review.** A second engine reads the change.
- **Pull request.** Mezkaa pushes the branch and opens the pull request. You test it and merge it yourself.

## What Mezkaa does and what the engines do

| Mezkaa does | The engines do |
| --- | --- |
| Creates branches and worktrees | Write code |
| Runs your build and test commands | Fix code when a check or a review fails |
| Decides when a ticket is done | Review code |
| Pushes branches and opens pull requests | |

An engine's claim that it finished counts for nothing. A ticket is done when Mezkaa's own checks pass. Engines only commit: they get no Git or GitHub credentials, and Mezkaa does every push and every pull request. Mezkaa never merges a pull request.

The engines are Claude Code, Codex CLI and Antigravity CLI.

## Roles

Mezkaa gives names to the jobs an engine can take. You choose which engine takes each job in **Settings** > **General** > **Engine roles**.

| Role | What it does | Where you see it |
| --- | --- | --- |
| **Orchestrator** | Plans the run, rules on decisions, is consulted on blockers, and writes the Roadmap's tickets. | **Settings** > **Engine roles**; the plan in the **Timeline** |
| **Mohawer** | Answers in Chat. It reads your project and never changes it by itself; ticket changes it proposes are shown, and you can undo them. | **Chat**. The name is Arabic for "the one you talk with". |
| **Judge** | Rules when a working engine hits a fork it cannot decide. The engine stops and asks, the Judge decides, and the ruling is saved for later runs on that ticket. The Judge is the Orchestrator's engine in this job, so it has no setting of its own. | **Timeline** events; the **Decisions** filter shows them |
| **Munazir** | Arabic for "the debater". Argues against the Orchestrator's rulings and challenges the Roadmap's tickets. | **Settings** > **Engine roles**; **Roadmap** |
| **Bahes** | Arabic for "the researcher". Studies the project, drafts the Roadmap and researches rivals on the web. Default: the Orchestrator's engine. | **Roadmap** |
| **Naqed** | Arabic for "the critic". Challenges Bahes's Roadmap draft. Default: Munazir's engine. | **Roadmap** |

Munazir should run on a different engine than the Orchestrator, and Naqed on a different engine than Bahes. On the same engine, each argues with itself, and Settings warns you.

Two more lists sit beside the roles: **Implementers** write, fix and repair code, and **Reviewers** review it. With none checked, every signed-in engine can do the job.

## Reviewer and author differ

When more than one engine is enabled, the engine that reviews a ticket is not the one that wrote it. A second engine catches what the first one is blind to. With only one engine, Mezkaa shows a warning and still runs.

## Where things live

Each component of a project, which is usually one repository, keeps a `.mezkaa/` folder in its root:

| Path | What it holds |
| --- | --- |
| `.mezkaa/config.toml` | The project's settings. It is the source of truth. |
| `.mezkaa/MEZKAA.md` | The brief Mezkaa generates about the component. |
| `.mezkaa/stories/` | The tickets, one Markdown file each. |
| `.mezkaa/features/` | One record per feature's pull request. |
| `.mezkaa/roadmap/` | The roadmap. It sits in the project's first component only, and is kept out of git. |
| `.mezkaa/wt/` | The worktrees Mezkaa makes for runs. They are kept out of your commits. |

Mezkaa also keeps its own database in the app's data folder, and secrets such as the Telegram bot token in your Keychain.

Branches that Mezkaa makes are named `feature/*` for a feature and `agent/<id>` for a single ticket. Mezkaa pushes only `feature/` branches, plus one exception: the first commit of a project you started from an idea, pushed once (see [The first push](10-chat-mohawer.md#the-first-push)).

Next: [Create a project](03-create-project.md).

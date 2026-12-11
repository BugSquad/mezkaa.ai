# Settings — General

This page covers the **General** settings: the ones that apply to every project. They choose which engine does which job, cap how long runs may take, check that your engines and tools work, and connect outside services. Change them once and every project follows, unless a project overrides a setting (see [Settings — Project](05-settings-project.md)).

## Open General settings

1. Click **Settings** at the bottom of the sidebar.
2. At the top, a switch has two segments. **General** is the first, and Settings opens on it. The second segment carries the name of the project whose tab is selected, for example **Tidepool**. It is off when no project tab is selected.

General is one long page. Its sections, from top to bottom, are **Engine roles**, **Limits**, **Engine sign-in**, **Antigravity**, **Design servers**, **Telegram**, **Machine check**, **Integrations** and **About**.

## Engine roles

**Engine roles** says which engine takes each job in a build run and on the Roadmap. The roles are explained in [Concepts](02-concepts.md#roles). An empty role means **Default**, and the field's hint says what the default is.

![Engine roles](images/04-settings-general-engine-roles.png)

The roles are in four groups:

- **Implementation** (building the code): **Orchestrator** and **Munazir**. Each is a drop-down with **Default**, **Claude**, **Codex** and **Antigravity**. The default Orchestrator is the first signed-in engine. The default Munazir is another signed-in engine.
- **Research** (the Roadmap and rival research): **Bahes** and **Naqed**, with the same choices. Bahes defaults to the Orchestrator's engine, Naqed to Munazir's engine.
- **Team and chat**:
  - **Reviewers** and **Implementers** are check boxes, one per engine. **Reviewers** review the code. They never review a ticket's author while another reviewer exists. **Implementers** write, fix and repair code. With none checked, every signed-in engine can do the job.
  - **Mohawer** (chat) is a drop-down. The default is Claude.

To change the roles:

1. Pick an engine for each role you care about. Leave the others on **Default**.
2. Click **Save engine roles**. A short message next to the button says whether it saved.

Settings warns you when Munazir is on the same engine as the Orchestrator, or Naqed on the same engine as Bahes: each then argues with itself in a fresh session, which is weaker. The warning does not stop you. If you set Mohawer to Codex, Settings also warns that on Codex, Mohawer can read any file on this Mac, secrets included.

A project can override any of these roles. Open the project's config and look under **Advanced**.

## Limits

**Limits** are caps on every run, for all projects. Spend is never a limit.

![Limits](images/04-settings-general-limits.png)

| Field | What it caps | Default |
| --- | --- | --- |
| **Run time (minutes)** | How long a run may go. After this, it starts nothing new and stops. `0` means no limit. | 120 |
| **Time per story (minutes)** | How much engine time one ticket may use before it parks. `0` means no limit. | 120 |
| **Fix rounds per story** | How many fix rounds a ticket gets after a failed review. At least 1. | 6 |
| **Stories at once** | How many tickets are worked on together. At least 1. A run's plan can only lower it. | 2 |

Click **Save limits** to keep your changes. A run reads the limits when it starts, so a change affects the next run.

Below the fields, **Keep the Mac awake during a run** is a check box, on by default. It saves at once when you click it. A closed lid still puts a MacBook to sleep.

## Engine sign-in

**Engine sign-in** tests each installed engine with a real, tiny call, so a signed-out engine shows up here and not in the middle of a run. Click **Test engine auth**. Page [Install](01-install.md#engine-sign-in) shows the steps and the result table.

![Engine sign-in](images/01-install-engine-sign-in.png)

A brief is generated only by signed-in engines, and it stops if none of the engines your roles name is signed in. Test the engines before the init step on the [Create a project](03-create-project.md#the-init-step-generate-each-components-brief) page.

## Antigravity

The **Antigravity** section is about the `agy` engine. Mezkaa tests that Antigravity keeps to its rules before it lets it run, and repeats the test whenever its version changes.

![Antigravity's safety check](images/04-settings-general-antigravity.png)

The **Safety check** line shows one of these:

- `Passed on <version>`.
- `Failed on <version>:` and the reason. While the check has failed, Mezkaa refuses to run Antigravity.
- `Could not run:` and the reason.
- `Not run yet on <version>`.
- `Checking…`, while the test runs.
- `Antigravity is not installed.`

The button reads **Run safety check** the first time. After a pass or a failure it reads **Check again**. It is off while a check runs and when Antigravity is not installed. A check can take several minutes. Click **Check again** after you update Antigravity or fix what made it fail.

When Antigravity is installed, a **Models** line lists what it reports. Mezkaa does not pick a model for it: it uses Antigravity's default.

## Design servers

**Design servers** lists, for **Claude** and **Codex**, the MCP servers a worker may use on a ticket that has design links. Every other server stays off for that worker. A server named after a design tool, such as Figma, starts ticked.

![Design servers](images/04-settings-general-design-servers.png)

Tick the servers you trust a worker to use for design. Click **Refresh** to list again. When the list is empty, the line says `No servers listed.` The Claude listing is a short engine run. Codex shows only the servers in its own config, not those of its apps or plugins.

When a project tab is selected, the list is read in that project's first component folder, so the project's own servers show. Otherwise it is read in an empty folder.

## Telegram

**Telegram** connects a bot so Mezkaa can send alerts and questions to your phone. Messages pass through Telegram's servers. The bot token stays in your Keychain. [Telegram](11-telegram.md) shows the setup step by step.

![Telegram](images/04-settings-general-telegram.png)

## Machine check

**Machine check** lists the tools Mezkaa drives and whether it can find them. Click **Run preflight check**. [Install](01-install.md#machine-check) explains the table.

![Machine check](images/01-install-machine-check.png)

## Integrations

**Integrations** holds the accounts Mezkaa can connect to. It shows a tile for each service, in two groups:

- **Task Management**: Trello, Jira, ClickUp and Asana.
- **Design**: Figma and Zeplin.

![Integrations](images/04-settings-general-integrations.png)

Click a tile to open it, and **← Integrations** to go back.

- **Trello** asks for an API key and a token. Paste both and click **Test connection**. The link **Get them here** opens Trello's page for them. Once it is connected, the tile shows `Connected as <name>.` and a **Disconnect** button. You pick a board and import its tickets from a component's config, as [Settings — Project](05-settings-project.md#project-config) describes.
- **Jira** asks for an account email, an API token and a site URL. **ClickUp** asks for an API token. **Asana**, **Figma** and **Zeplin** each ask for a personal access token.

For all but Trello, click **Save** to store what you typed, and **Clear** to remove it. A saved value shows as `•••••••• (saved — type to replace)`. Credentials are stored locally in your OS keychain.

## About

**About** shows the app's name and version, its copyright and license, and a **Source code** button that opens the repository.

![About](images/04-settings-general-about.png)

Next: [Settings — Project](05-settings-project.md).

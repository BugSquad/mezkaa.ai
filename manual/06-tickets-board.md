# Tickets and the Board

This page shows how to write a ticket, approve it, and keep track of it on the Board. A ticket is a Markdown file that says what to build. The Board is where you see every ticket of a project in columns, and moving a ticket into **Ready** is how you approve it. When you finish this page you have a ticket that is ready to run. [Runs](07-runs.md) covers starting it.

## The ticket file

Each ticket is one Markdown file in the component's `.mezkaa/stories/` folder. A file is a ticket when it starts with a block of settings between two `---` lines. This block is called the frontmatter. A Markdown file without it is not a ticket, and Mezkaa ignores it. A file whose frontmatter cannot be read still shows on the Board, as a card marked `parse error`, so you can find and fix it.

Only `id` and `title` are required. A short ticket looks like this:

```markdown
---
id: TIDE-13
title: "Show tide times on the home screen"
priority: high
status: ready
depends_on: [TIDE-12]
---

## Requirements
1. The home screen lists today's high and low tides, soonest first.
2. Each row shows the time and the height in metres.
3. Handle Loading, Empty and Error states.

## Acceptance Criteria
- [ ] Given tide data, When the home screen opens, Then today's tides are listed in time order.
- [ ] Given no data, When the home screen opens, Then an empty-state message shows.
```

The engine that works on the ticket is given its title and everything under the frontmatter. Write the body for it: be specific, and say which states the screen must handle. The review that follows checks the change against your requirements and acceptance criteria, so write criteria you can test.

### The sections

A new ticket starts from a template with these sections. Remove the ones you do not need.

| Section | What goes in it |
| --- | --- |
| **User Story** | As a person, I want something so that a benefit. |
| **Context** | Where this fits and what exists today. |
| **Requirements** | Numbered and specific. This is what the engine implements. |
| **UI / Design Notes** | What the design does not make obvious: spacing, responsive rules, placeholders. |
| **Data / API Contract** | Endpoints, request and response shape, error mapping. |
| **Acceptance Criteria** | Testable lines, as Given, When, Then. |
| **Out of Scope** | What the ticket must not touch. |
| **Technical Notes / Constraints** | Where files go, patterns to follow, code to reuse. |
| **Definition of Done** | A short checklist. |

Mezkaa's own checks decide that a ticket is done, whatever the checklist says. The template also has `qc` and `references` blocks and a `deliverables` list. They stay in the file, but a run does not use them: visual checks are off, and the engine is told to skip them.

### The settings you edit

| Key | What it does |
| --- | --- |
| `id` | The ticket's id, such as `TIDE-13`. Never reuse one. |
| `title` | The card's title. Short and in the imperative. |
| `status` | Where the ticket stands. `backlog` keeps it out of runs and `ready` approves it. A run writes the others itself. |
| `priority` | `high`, `medium` or `low`. Priority orders runs: `P0` first, then `P1`, `P2` and `P3`. `high` counts as `P1`, `medium` as `P2` and `low` as `P3`. No priority counts as `P2`. |
| `depends_on` | A list of ticket ids that must finish first, such as `[TIDE-12]`. See [Runs](07-runs.md#what-a-run-does). |
| `component` | Which component's code the ticket changes. |
| `feature` | The feature, and so the branch and pull request, the ticket belongs to. When it is empty, Mezkaa uses a label or the ticket's own key. |
| `labels` | Free tags, shown on the ticket's panel. A label can also name the feature when `feature` is empty. |
| `type`, `platform`, `estimate` | Notes for you. They show on the ticket's panel and do not change how it runs. |
| `design` | Design links. Add them in the app, see [Design links](#design-links). |

## The Board

Click **Board** in the sidebar. The Board needs a project tab: the **All** tab has none, and **Board** is off there.

![The Board of the Tidepool project](images/06-tickets-board-board.png)

The bar at the top has:

- a **Component** drop-down, when the project has more than one component. It starts on **All components**.
- **↻ Refresh**, which reads the tickets from disk again. Use it after you add or edit a ticket file outside Mezkaa.
- **Open Folder**, which opens the `.mezkaa/stories/` folder in Finder.
- **+ New Story**, which makes a new ticket. It is off, with a tooltip, until you pick one component.

### The columns

A project with no imported board has six columns, one for each state a ticket can be in:

| Column | What it means |
| --- | --- |
| **Backlog** | Written, not approved. A run never picks it up. |
| **Ready** | Approved. The next run takes it. |
| **In progress** | An engine is working on it. |
| **In Review** | Its work passed Mezkaa's checks and the review, and sits on its feature branch. |
| **Testing** | Its pull request is open, and the ticket waits for you to test and merge it. |
| **Done** | You finished it. |

A column called **Needs you** appears after **In progress** while a ticket is parked, because it needs a decision from you. [Runs](07-runs.md#when-a-ticket-needs-you) shows how to answer it. You cannot drag a card into **Needs you**.

Mezkaa moves cards through **In progress**, **In Review** and **Testing** as a run goes. It never moves one to **Done**: you do, after you merge its pull request. A ticket that depends on another one outside the run counts it as finished only when it is in **Done**.

A card shows the ticket's id and title, its component and priority, and a mark when something is wrong:

- **▶ running**: an engine works on it now.
- **🚩 blocked**: it cannot run. Hover over the mark to see why.
- **⚠ needs human**: it is parked.
- **parse error**: its file could not be read.

A card in **In progress** also shows what it is doing, for example `Claude coding` or `Codex reviewing`. A card in **Ready** or **In progress** has a **▶ Run** button when no run is active. It runs that one ticket apart from any run. See [Run one ticket](07-runs.md#run-one-ticket-from-its-card).

### Move a card

Drag a card to another column. You can also click the card and pick a column in **Move to…** on its panel.

- A move is refused while a run is active (`A run is active. Move the card when it has stopped.`) and while that ticket is running.
- A ticket that a plan split into phases cannot be moved.
- A card dropped on its own column does not change.
- Moving a card to **Backlog** clears its `feature` line.
- Moving a parked card back to **Ready** puts it back in the next run.

### Approve a ticket

A ticket is approved when it is in **Ready**. Nothing runs before that. A ticket you make with **+ New Story** starts in **Backlog**. Move it to **Ready** when it is written.

## Create a ticket

1. Pick the component, if the project has more than one.
2. Click **+ New Story**. A dialog titled **New Story** opens. Its **Story ID** field already holds the project's next key, for example `TIDE-24`.
3. Keep the id, or type another of the form `TIDE-<number>` that no ticket or roadmap feature uses.
4. Click **Create**.

![The New Story dialog](images/06-tickets-board-new-story.png)

Mezkaa writes the file `.mezkaa/stories/TIDE-24.md` from the template, with the title `New Story`, and shows it in Finder. The card appears in **Backlog**. Open the file in your editor, replace the title, and write the requirements. Then move the card to **Ready**. Click **↻ Refresh** first if it is not there yet. You can also ask Mohawer to write or edit a ticket in [Chat](10-chat-mohawer.md).

## The ticket's panel

Click a card. A panel opens at the right, with the card's id, its title and a **✕** that closes it.

![A ticket's panel](images/06-tickets-board-details.png)

From top to bottom it shows:

- **Move to…**, the drop-down described above.
- The chips: type, priority, status, estimate, platform, component and labels.
- **Depends on**, with a chip for each ticket id.
- **Design**, see below.
- **Decisions (n)**, a fold that lists what the [Judge](02-concepts.md#roles) ruled on this ticket in earlier runs, when there are any.
- The ticket's text.

The panel does not edit text. Edit the file, or ask Mohawer, and click **↻ Refresh**. The one thing you change in the panel is the design links.

## Design links

A design link points a worker at a screen design. Add one to a ticket that builds a screen.

1. Click the card, and find the **Design** section on its panel.
2. Paste the link in **Paste a design link…**.
3. Type a short name in **Label (optional)**, such as `Empty state`.
4. Click **Add**. To remove a link, click the **×** next to it.

![The Design section with a link added](images/06-tickets-board-design-links.png)

Mezkaa names the tool from the link's address: Figma, Penpot, Zeplin, Sketch, Framer or Stitch. Any other address shows as **Design**. Its rules:

- A link must start with `https://` and hold no spaces.
- A label is one line of at most 60 characters.
- A ticket holds at most 20 links, and the same link twice is refused.
- The links cannot change while the ticket is running.

Only you write design links. No engine adds one, and a Trello import drops any it finds. The links go to the worker in its prompt. To let the worker open them, tick the design tool's server under **Design servers** in [Settings — General](04-settings-general.md#design-servers). A worker reaches no MCP server on a ticket without a design link, and on one with a link it reaches only the servers you ticked. The review is given the link text.

A ticket that has `figma_file` or `frames` in its frontmatter lists them above the links, without a **×**.

## Guided Play

**Guided Play** is the **☰** button at the right end of the status strip. It lets you start a run on the tickets you choose, and not on every ready one. It opens a dialog titled **Guided Play: Tidepool**.

![Guided Play](images/06-tickets-board-guided-play.png)

The dialog lists the tickets a run could pick up:

- Tickets in **Ready** or **In progress**, each with a check box, its id, its title and a chip that reads `ready` or `in progress`.
- Blocked tickets, greyed out, with a chip that says `blocked` and why.

**Select all ready (n)** ticks every ticket you can pick. Starting from this dialog is covered in [Runs](07-runs.md#start-a-run-on-chosen-tickets). The button stays off when a run is going, or when another project has one. A tooltip says why.

## Import tickets from Trello

You can fill a component's Board from a Trello board. The import is one-way: Mezkaa reads cards from Trello and never writes to it. The steps are in [Settings — Project](05-settings-project.md#project-config), under **Stories from Trello**. What matters for the Board:

- A component has one Trello board. Its lists become the component's Board columns, in the board's order. Picking a different board later replaces the columns. The tickets keep their state.
- You tick the lists whose cards you want. Every list becomes a column, ticked or not. With nothing ticked the button reads **Import columns only**.
- For each list you choose its **State in Mezkaa**: **Backlog**, **Ready**, **In progress**, **In Review**, **Testing** or **Done**. Mezkaa guesses from the list's name, and you can change it. A card takes the state of its list.
- A card imported into a **Ready** list is flagged and set to `blocked` when it has no requirements, or when it is a `ui` ticket with no design link. Add a design link and a ticket blocked only for that reason becomes ready.
- **Enhance stories with AI** has an engine rewrite each card to the template. It may take longer.
- Importing again adds only the cards that are new. A card already imported is skipped.

Each state tags its column: the column header shows the state beside its name. An imported board's columns can be reordered. Drag the handle at the right of a column's header. The order is saved with the component.

Next: [Runs](07-runs.md).

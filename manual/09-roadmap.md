# Roadmap

The Roadmap is where Mezkaa proposes what to build next. It studies your project, shows you what it understood, proposes features, and writes tickets for the ones you keep. You decide at every step. Nothing reaches the Board until you approve it. When you finish this page you can generate a roadmap, keep or drop its features, and put the tickets of a feature on the Board.

The Roadmap uses the roles [Bahes and Naqed](02-concepts.md#roles) to study the project and propose features, and the [Orchestrator and Munazir](02-concepts.md#roles) to write tickets. Set them in [Settings — General](04-settings-general.md#engine-roles). A generation and a run share the engines' usage.

The Roadmap's files live in the project's first component, in `.mezkaa/roadmap/`, and are kept out of git. A generation changes nothing in your repository and nothing on the Board. Only an approval writes tickets.

## Generate a roadmap

Click **Roadmap** in the sidebar, with the project's tab selected. A project with no roadmap shows a short form.

![The Roadmap before the first generation](images/09-roadmap-empty.png)

1. In **Direction (optional)**, say what to focus on, for example `Focus on the command-line tool; keep the web app as it is.`. At most 2,000 characters.
2. Under **Lenses**, tick what to study. There are six: **Code improvements**, **UI/UX**, **Documentation**, **Security**, **Performance** and **Code quality**. All start ticked. Tick at least one.
3. Under **Rivals**, leave **Research rivals on the web** ticked to have Bahes look up apps like yours. It sends your product description to a web search, and the line under the box says so. The box is off when Bahes is not Claude, Codex or Antigravity.
4. Click **Generate roadmap**.

When the button is off, a line under it says why.

### Follow the generation

The screen shows the stages, each with a count such as `2 of 7 done`.

![A roadmap being generated](images/09-roadmap-generating.png)

1. **Study.** For each component, a **Survey** row, then one row for each lens. A row shows `waiting`, a live line, `✓ 3 min`, or `✓ unchanged since the last study` when the code has not changed.
2. **Understanding.** Bahes writes what it understood about the product.
3. **Rival research.** Only when you ticked the box.
4. **Features.** Bahes drafts the features. Naqed challenges the draft. Bahes rules on the objections.

A **Log** fold lists every row. You can leave the screen: the run goes on, and a notification tells you when it needs you. The **Roadmap** item in the sidebar shows a mark while a generation runs or waits for you.

A project with no code, made from an idea, has no survey and no lenses. Its understanding comes from the files the brainstorm wrote. See [Chat with Mohawer](10-chat-mohawer.md#start-a-project-from-an-idea).

### Stop, Continue and Start over

Click **■ Stop** to end the generation. It shows `Stopped by you`, or `Stopped: <reason>` when it failed. Two buttons follow:

- **Continue** goes on from where it stopped. A result that was already paid for is kept, so a finished run does not repeat.
- **Start over** forgets this generation's results. A dialog asks first. The roadmap you already have stays.

If Mezkaa is closed during a generation, it shows as stopped the next time you open it.

## Check the understanding

The generation stops once to show you what it understood. The page is titled **What Mezkaa understood**. Nothing goes on until you click **Continue ▸**.

![The understanding page](images/09-roadmap-understanding.png)

Every text on the page is yours to edit:

- **The product** and **Who it is for** are text boxes. A change saves when you click out of the box.
- **What it does today**, **What is missing** and **Limits** are lists. Click **＋ Add** to add a line, **✎** to edit one, **✕** to remove one. A line in **What is missing** also has **Why it matters**.
- **Questions Mezkaa could not answer from the code** show each question with `Assumed: …`. Type your answer in **Your answer**.

A line you wrote or changed gets a **yours** chip. A line that is new since the last generation gets **New**.

Fix what is wrong, because the features follow from this page. Click **Continue ▸** when it is right. If an earlier roadmap exists, **Show the roadmap** lets you look at it first.

## Rival research

When you ticked **Research rivals on the web**, Bahes searches the web for apps like yours and writes down what they do. It reaches the web and nothing else: it cannot read your files or run a command. It runs after you continue from the understanding.

A rival shows up in two places. A feature card has a chip with the rival's name, and `+2` when there are more. In a feature's panel, under **Evidence**, each rival point has the rival's name and a **Source ↗** link. A link opens in your browser. A rival point that Bahes did not use is listed, with a reason, under **Not used** (see below).

## The board

When the generation ends, the Roadmap shows a board of five columns.

![The roadmap board](images/09-roadmap-board.png)

| Column | What it holds |
| --- | --- |
| **Proposed** | Features to decide on. Each card has **Keep** and **Drop**. |
| **Kept** | Features you want. Mezkaa drafts their tickets. |
| **Tickets written** | Drafts that are not on the Board yet. You read them, then approve. |
| **On the Board** | Real tickets. Click one to open it on the Board. |
| **Dropped** | Features you turned down. The column is folded to `Dropped (n) ▸`. Click it to open it. |

A feature card shows its key, such as `TIDE-14`, and its title. Its chips are:

- when to build it: **Now**, **Next** or **Later**
- its kind, such as **Feature** or **Security**
- the rival chip, when rival research found one
- its priority and size, for example `Must · M`
- **New**, when this generation proposed it
- **yours**, when you added it

A warning line shows when Naqed objected: `⚠ Naqed disagrees`, or `⚠ Naqed found it in the code` when Naqed found the feature already built.

Decide with the buttons, or drag a card into **Kept**, **Dropped** or back into **Proposed**. A feature whose tickets are on the Board can no longer be changed.

The header has more controls:

- The kind drop-down filters the board by kind. Its first choice is **All kinds**.
- **＋ Add feature** adds one of your own. Give it a **Title** and say **What it is**. It goes straight to **Kept**, marked **yours**.
- **Understanding** reopens the understanding page.
- **Not used (n)** opens a panel of what Mezkaa left out: **Left out by the checks** (features that failed a check), **Findings not used** (each with **Add as feature**, and the reason) and **Rival points not used** (each with the reason).
- **↻ Generate again** opens the form again as **Generate again**. Kept, edited and dropped features stay as they are, and undecided proposals (**Proposed**) are replaced.

## Open a feature

Click a card. A panel opens at the right.

![A feature's panel](images/09-roadmap-feature.png)

At the top are the feature's chips and these buttons, depending on its state: **Keep**, **Drop**, **Back to proposed**, **Restore**, **Write tickets**, **Approve**, **Write again** and **Edit**. **Edit** changes the title, the **What** text, **Priority**, **Size** and **Horizon**. A line you save is marked **yours**.

Below them:

- **What** and **Why**.
- **Evidence**: where the feature comes from. It can be a file path, a finding of a lens, a ticket on your Board, a line of the understanding, a rival point with its **Source ↗** link, **Your direction** or **Added by you**.
- **Builds on**: files the feature extends. **Depends on**: features that come first. **Related tickets on the Board**: tickets that already do part of it.
- **Naqed disagrees**: Naqed's objection and, when Bahes answered, **Bahes:** and its reply. When Naqed found the feature in the code, the paths are listed. The objection does not stop you. It tells you what to weigh.
- **Tickets**: the feature's drafts, and its tickets on the Board.

### Decisions

Each feature is **Proposed**, **Kept** or **Dropped**. Click **Keep** or **Drop** on the card or the panel. **Back to proposed** and **Restore** undo a decision. Keep a feature when you want it built. Drop one to take it off the board without deleting it.

## Write the tickets

1. Keep the features you want.
2. Click **Write tickets** on the **Kept** column's head to write for every kept feature, or on one feature's panel.
3. Wait. A banner reads `Writing tickets · 1 of 3 features done`, and a card shows `Writing tickets · Draft…`. Click **■ Stop** to end it.

For each feature the Orchestrator drafts tickets, Munazir challenges them, and the Orchestrator rules when it needs to. The drafts then appear in **Tickets written**. A feature that failed shows `Not written: <reason>`. A note `Not challenged: Munazir's run did not finish` means no one argued with the drafts, so read them closer. A draft a check refused is listed under **Left out by the checks**.

Click **Write again** on a feature to write its tickets again. A dialog asks for an optional **Note to the writer**, at most 500 characters. It warns you first when this would drop your edits or links.

## Read, edit and approve the drafts

Click a draft in **Tickets written**. Its panel shows `Draft 1 of 3`, its type and estimate, its component and `Not on the Board yet`.

![A ticket draft](images/09-roadmap-drafts.png)

The panel has the ticket's sections: **User story**, **Context**, **Requirements**, **UI / Design notes**, **Data / API contract**, **Acceptance criteria**, **References**, **Depends on** and **Design links**.

- **Edit** changes the text. **Save** keeps it, and the draft gets an **edited** chip.
- **Delete** removes the draft after you confirm.
- A draft on the Board cannot be edited or deleted.

### Design links on a draft

Add a design link to a draft in the **Design links** section, the same way as on a ticket. The rules are in [Tickets and the Board](06-tickets-board.md#design-links). The links go to the Board ticket when you approve. Only you write them. **Write again** loses the links of a draft it replaces, and it asks first.

### Approve

Click **Approve** on a feature, or **Approve all** on the **Tickets written** head. Mezkaa checks the drafts against the Board again. If they pass, it writes one ticket for each draft, with status `ready`, and the feature moves to **On the Board**. The feature shows `3 tickets are in Ready on the Board.` A refusal appears in words, and nothing is written.

**Approve** is off while a draft has an open edit. The tooltip says `Save or cancel the open ticket edits first.`

An approved ticket is a normal ticket. A [run](07-runs.md) picks it up like any other in **Ready**. Each ticket is written once. A second approval writes only the tickets that were missing.

Next: [Chat with Mohawer](10-chat-mohawer.md).

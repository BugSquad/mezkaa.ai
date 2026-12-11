# Runs

This page shows how to start a run, follow it, and deal with what stops it. A run takes your approved tickets and works on them one after the other, with no one at the keyboard. When you finish this page you can start a run, read its status, answer a ticket that needs you, and find out what happened afterwards. [Pull requests](08-pull-requests.md) covers what a run delivers.

One project runs at a time. While a project has a run, the **▶ Run** button of every other project is off, and its tooltip names the project that is running.

## Start a run

Click **▶ Run** at the left of the status strip, under the project tabs. It starts every ticket in **Ready**. The ticket's status must be `ready`, empty or `in_progress`. See [Tickets and the Board](06-tickets-board.md#approve-a-ticket).

The strip has no buttons on the **All** tab, so select the project's tab first. The button is off when another project runs, and hover over it for the reason. After you click it:

1. The strip shows the steps Mezkaa takes before the first ticket: `Starting · checking engine sign-in`, then `checking GitHub access and tools`, `running the checks on the base` and `planning the run`, each with a clock.
2. The app opens the **Board**. Cards move to **In progress**, and each shows what it is doing.

Mezkaa skips a ready ticket that waits on one that cannot run (parked, in **Backlog**, or running on its own from its card). It records why in the run's log.

### Start a run on chosen tickets

To run only some tickets, click **☰**, the Guided Play button, next to **▶ Run**.

1. In the dialog titled **Guided Play: Tidepool**, tick the tickets to run, or click **Select all ready (n)**.
2. Click **▶ Play these n**. The number is how many you ticked.

![Guided Play with the ready tickets ticked](images/07-runs-picker.png)

If a ticket you picked depends on a ready ticket you did not pick, Mezkaa adds that one, and the strip says `Also running TIDE-12 (needed by your selection)`. If it depends on a ticket that cannot run, the start is refused, and the reason shows in the dialog. The dialog's list is described in [Tickets and the Board](06-tickets-board.md#guided-play).

### Run one ticket from its card

A card in **Ready** or **In progress** has a **▶ Run** button when no run is active. It opens a small dialog titled **New Agent**, with one button for each engine that is installed: **Claude**, **Codex** or **Antigravity**. Pick one.

This is a single engine run on that ticket, apart from any run. It makes a branch `agent/<id>` in a worktree, lets the engine write the code, commits it, and sets the ticket to **In Review**. It does no review, and opens no pull request. The app switches to **Timeline** > **Agents** to show the output.

## What a run does

For every ticket, a run goes through these steps.

1. **Plan.** Before the first ticket, the [Orchestrator](02-concepts.md#roles) plans the run. It can put the tickets in order, add dependencies you did not write, split a large ticket into phases, mark a ticket to run alone, name tickets that touch the same code and must not run together, group tickets into features, and lower how many run at once. The plan and anything Mezkaa dropped from it are lines in the Timeline. If a plan breaks a rule, Mezkaa drops it whole and uses its own order: priority, then the Board's order. The Orchestrator plans again after a park or an answer.
2. **Worktree.** Each ticket gets its own branch, `agent/<key>`, in a worktree under `.mezkaa/wt/`. The branch is cut from the ticket's feature branch, `feature/<name>`. A feature is a group of tickets that ship as one pull request.
3. **Author.** An implementer engine writes the code. It gets the ticket's text and design links, and its work is committed on the ticket's branch.
4. **Checks.** Mezkaa runs the component's check commands in the worktree. It ran them on the base first, so a failure that was already there does not count against the ticket. A new failure does. The engine's claim that it finished counts for nothing. See [Settings — Project](05-settings-project.md#checks).
5. **Review.** A different engine, when more than one is enabled, reads the change against the ticket. It lists each issue as blocking or minor, and fails the ticket only for a blocking one.
6. **The Judge.** When a working engine reaches a fork it cannot decide, it stops and asks. The [Judge](02-concepts.md#roles) decides, and the ruling is saved on the ticket. The rulings show under **Decisions** on the ticket's panel and in the Timeline.
7. **Fix rounds.** When the checks or the review fail, an engine fixes the code, and the checks and the review run again. A ticket gets **Fix rounds per story** of these, 6 by default. When they run out, or the same finding comes back, the ticket parks.
8. **Merge into the feature.** A ticket that passes goes to **In Review**, and Mezkaa merges its branch into the feature branch.
9. **Push and pull request.** A feature's pull request opens when every ticket in it has settled (in review, parked or failed) and at least one is in review. The pull request is a draft while any ticket in it is parked or failed. Its tickets then move to **Testing**. Mezkaa pushes only `feature/*` branches. A branch that changes CI files, editor tasks, git hooks or an engine's settings folder is not pushed: it waits for you to review it and push it yourself. Mezkaa never merges a pull request.

A ticket can wait for more than its `depends_on`: for its place in the plan, a dependency the plan added, a conflict with a ticket that is running, or an `alone` mark. A ticket that depends on a ticket that parks parks too, with `blocked by TIDE-12`, so its feature can still be delivered.

## The status strip

The strip sits under the project tabs on every screen of a project. From left to right:

![The status strip during a run](images/07-runs-strip.png)

- The run's state. It reads `Idle`, `Last run finished` or `Stopped by you` when nothing runs. While a run starts, it reads `Starting · <step> · 0:12`. While it runs, it reads `2 working · 1 queued`, or `Running`. While it stops, it reads `Stopping · 1 still working`.
- **n needs you**, when something needs a decision. Click it to open Notifications.
- `n of m done`, the tickets of the project that are done.
- `<engine> waits for its usage limit until 14:30`, when an engine is out of usage until then.
- A small icon for what the run is doing: planning, writing code, reviewing or working.
- **▶ Run**, which turns into **■ Stop** while a run goes. **■ Stop** lets the working engines finish and starts nothing new. While it stops, the button reads **■ Force stop**, which ends the engines now.
- **☰**, Guided Play, described above.
- **▾**, **Run details**. It opens a panel with the money spent (`~$0.00 spent`, for your information only), the engines taking each role, any engine that has slowed or stopped, and the run's start time.

On the **All** tab the strip shows one chip for each project that has a run or a need, such as `● Tidepool · 2 working · 1 needs you`. Click a chip to open that project. The dot on a project's tab is red when it has a need, green while it runs, and grey otherwise.

If Mezkaa was cut off during a run, it starts that run again at the next launch. The line `Resuming the run that was cut off at 14:02` shows under the strip.

### The usage meters

The bottom of the sidebar shows a meter for each engine your roles use. It shows the percent of the engine's usage window that is spent. Hover over a meter to see when the reading was taken and when the window resets. Antigravity has no percent: it reports tokens. An engine with no reading yet shows `—`.

Mezkaa watches these meters during a run. At 80 percent an engine drops to one run at a time, and its meter turns amber. At 95 percent it starts nothing new on that engine until the window resets, and the meter turns red. The strip then shows when it will continue.

### The working line

The thin moving line under the strip is a different thing. It shows while Mezkaa does a short job, such as writing pull request descriptions, writing the Roadmap's tickets or importing from Trello. Hover over it to see which jobs. It is not the run. A run shows in the strip only.

## Follow a run on the Board

The **Board** is the best view of a run. Each ticket moves across the columns, and a card in **In progress** says what it is doing: `Claude coding`, `Codex reviewing`, `Orchestrator unblocking`, or `waiting: rate-limited until 14:30`.

![A run in progress on the Board](images/07-runs-in-progress.png)

Cards cannot be moved by hand while a run is active.

## When a start is refused

When Mezkaa cannot start, it shows a red line under the strip. It reads `Run didn't start:` and the first reason, for example `Run didn't start: Nothing is ready to run`. When there is more than one reason, a button `(2 more)` shows the rest. Click **✕** to dismiss the line. The project's tab also gets a red dot while the line shows.

Two common reasons are that no ticket is in **Ready**, and that a ticket depends on one that is not finished and not in the run (`merge its PR first`). Fix the cause and press **▶ Run** again.

## Limits stops

The [Limits](04-settings-general.md#limits) in Settings stop a run in three ways.

- **Run time.** When a run reaches its time, it starts nothing new, lets the working tickets finish, and stops. A notice titled `Mezkaa stopped: time limit reached` appears under **Needs you**, with an incident report and **Start again**.
- **Time per story.** A ticket that uses its engine minutes parks with `story time limit (120 min) reached`. Its notice lists what to do under **What to do**: raise the time per story under Limits in Settings, then set the ticket back to **Ready**.
- **Fix rounds per story.** A ticket whose fixes run out parks with `review/checks still failing after 6 fix rounds`, and what is still failing.

A stop for usage is different: an engine that is out of usage waits until its window resets, and the run goes on with the others.

## When a ticket needs you

A ticket parks when it needs a person: its checks or review still fail after the fix rounds, a decision stays open after the Judge's tries, it hit its time limit, or a ticket it depends on parked. A park leaves the rest of the run going.

A parked ticket moves to the **Needs you** column of the Board, and the strip shows `n needs you`. Click it, or click **Chat** in the sidebar and then **Notifications**. The list has two groups: **Needs you**, and **Earlier**, which holds what already happened.

![Notifications with a parked ticket](images/07-runs-needs-you.png)

Click the ticket. The detail shows what happened, what was tried and what to do, and buttons such as **Open ticket** and **Open report**.

### Answer a parked ticket

Under **Your answer** you can answer without leaving the screen.

1. Type a note for the worker in **A note for the worker**. It is optional, and at most 2,000 characters.
2. Click one of the buttons the ticket offers:
   - **Try again** puts the ticket back in the run. Once you type a note, the button reads **Try again with a note**, and the worker reads the note first.
   - **Use Claude instead**, **Use Codex instead** or **Use Antigravity instead** (one button for each other engine) puts it back, with that engine working on it, for this ticket only. The engine that wrote it never reviews it.
   - **Allow once** shows when the ticket stopped because it could not write to a path. The line `Allow writing to <path> once` says which one. The permission lasts until the ticket settles, and Mezkaa never saves it.

![Your answer on a parked ticket](images/07-runs-answer.png)

A ticket that waits for another one says `Answer TIDE-12 first.`, with a link, and offers no buttons. An answer is accepted once. Under the buttons a line says what happened, for example `TIDE-13 is going back into the run.`

When no run is active, an answer starts a run for the ticket. When a run is active, it takes the answer between two steps. If a Start is going, the ticket goes in when the start finishes. You can also answer from your phone, see [Telegram](11-telegram.md).

### Start again

When a run stops, its notice has a **Start again** button. It starts the tickets that had not reached **In Review** when the run stopped. It shows only for the latest run of the project, and only while nothing runs. After you click it the notice reads `Started again`.

## The Timeline

Click **Timeline** in the sidebar. It has two tabs, **Events** and **Agents**.

### Events

**Events** is the history of the project's runs, one line for each thing that happened: the plan, each step of each ticket, rulings, parks, and pull requests.

![The Timeline's Events tab](images/07-runs-timeline-events.png)

At the top are three filters.

- **Run** picks a run. It starts on the newest, and **All runs** shows up to the newest 30.
- **Show** has **All**, **Decisions**, **Problems** and **PRs**.
- **Ticket** shows one ticket. Click a ticket id in a line to filter by it, and **Open TIDE-13 on the Board** jumps to its card.

A live run adds lines as they come. Scroll up and the list stops following. A line can carry **Open report** and **Open PR** buttons.

### Agents

**Agents** shows the engines' output as it streams.

![The Timeline's Agents tab](images/07-runs-timeline-agents.png)

- **Main Terminal** holds the run's own log, with the Judge's decisions.
- Each engine run gets its own cell, titled with the ticket's id, an engine badge, and a status: `running…`, `checking…`, or `done · 3 files · agent/TIDE-13`.
- **⤢** expands a cell and **▢** restores it. **✕** closes it. Closing a cell of a running agent stops that run.

Agents shows only what ran since Mezkaa opened. Events keeps the history.

## Reports

A report is a Markdown file that explains a stop. Mezkaa writes one when a run stops for a real reason, when a ticket parks, when a pull request fails, and a summary when a run ends. **Open report** and **Open summary** on a notice, a Timeline line or a pull request card open it in a window titled **Report**. **Close** shuts it.

![A report](images/07-runs-report.png)

Next: [Pull requests](08-pull-requests.md).

# Pull requests

This page shows what Mezkaa delivers and what you do with it. Mezkaa opens a pull request for each feature, and the **Pull requests** screen lists them. You test the pull request and merge it yourself. When something is wrong, you write feedback on the card, and Mezkaa runs a fix round on the same pull request. When you finish this page you can read a card, read a description, and send your first round of feedback.

## What Mezkaa does on GitHub, and what it never does

Mezkaa writes to GitHub in four ways:

- It opens a pull request.
- It edits the pull request's title and description.
- It marks a draft as ready for review, or returns a pull request to draft.
- It posts one summary comment for each feedback round, on each pull request the round touches.

It pushes only branches named `feature/*`. It never merges a pull request, never closes one, never reviews or approves one, never resolves a thread and never replies to a single comment. Engines get no GitHub credentials. Mezkaa does every push itself, with the GitHub CLI you signed in during [Install](01-install.md).

## Open the screen

Click **Pull requests** in the sidebar. The screen shows the selected project's pull requests, one card for each feature. It asks GitHub for the state of each pull request when it opens, and again when you click **↻ Refresh**. Each repository gets its own pull request, so a feature that spans two components has one card with two rows.

![The Pull requests screen](images/08-pull-requests-list.png)

A card has these parts:

- The feature's name and when Mezkaa opened the pull request, for example `opened 12 Dec 09:41`.
- One row for each repository. A row shows the component, the pull request's number as a button, its state, the branch it merges into (`into main`) and, when other pull requests must merge first, `merge after #9`. The number opens the pull request in your browser.
- The state: **Open**, **Draft**, **Merged**, **Closed**, or `state unknown` when GitHub could not be reached.
- **⚠ Incomplete**, when a ticket in the feature parked or failed. Hover over it to see which tickets.
- **Tickets:**, with `✓ TIDE-12` for a ticket that is in the pull request and `⏸ TIDE-13 parked: <reason>` for one that is not. Click an id to open the ticket on the Board.

A feature gets its pull request when all its tickets have settled and at least one is in review. See [Runs](07-runs.md#what-a-run-does). A pull request is a draft while a ticket in it is parked or failed.

When the screen has no cards it says `No pull requests yet.` When GitHub cannot be reached, it says `Couldn't reach GitHub. Showing saved details.`

When a pull request could not be opened or updated, the card shows a red line, such as `The PR didn't open: <reason>`. It has **Open report** and **Open notification** buttons.

## Read the description

Mezkaa writes each pull request's description. A read-only engine run, on the [Orchestrator](02-concepts.md#roles)'s engine, reads the tickets and the diff, and writes the top three sections. While it works, the description says `Writing the description…`. If the run fails, the description says why, in one phrase such as `timed out`, and keeps the ticket text. **↻ Refresh** tries again.

The description has these sections, in this order:

1. **What changed.** A short list. Under it a **Not done:** list holds anything the run says it left out. It shows only when there is something to list.
2. **Why.** The reason for the change, taken from the tickets.
3. **How to test.** Steps you can follow, as a checklist.
4. **Merge order.** Which other open Mezkaa pull requests this one must merge after. It reads `Independent: can merge on its own.` or `Merge after #9.`. When two pull requests contain each other's work, it says to merge them back to back. When Mezkaa cannot read the branches, it says so and does not guess.
5. **Stories.** The tickets in the pull request.
6. **Not finished.** The parked or failed tickets, with the reason. It shows only when there are some.
7. **Decisions to confirm.** What the [Judge](02-concepts.md#roles) decided during the run. Check each one, and say so on the pull request if you disagree.
8. **Already failing on `main`.** Checks that failed on the base branch before this work. They did not come from this feature. This section and the next two show only when they have something to say.
9. **Out-of-scope changes kept.** Changes outside the ticket that the Judge let stand, with the reason.
10. **Linked PRs.** The same feature's pull requests in other repositories.

The description ends with `Built by Mezkaa. Mezkaa never merges; please test and merge yourself.`

![A pull request's description on GitHub](images/08-pull-requests-github.png)

The text the engine writes is plain text only. Mentions, issue links, pictures and HTML are made inert. It is a summary of the diff, not a promise: check it against the code.

## Test and merge

1. Open the pull request from its card.
2. Follow **How to test**.
3. Merge the pull requests in the order **Merge order** gives.

Mezkaa has no merge button, and no setting adds one.

## Send feedback

When the pull request is not right, add points to the card's **Feedback** block. A point is one thing to fix. Mezkaa turns the points you choose into a new ticket, runs it, and pushes the fix to the same pull request. One batch of points is a round.

![The Feedback block on a card](images/08-pull-requests-feedback.png)

The block's top line shows when Mezkaa last checked GitHub, for example `checked 3 min ago`. Under **New** it lists the points that are not sent yet.

### Type a point

1. Click the box that says **Add a point…**, and describe what is wrong. At most 2,000 characters.
2. To add a picture, click **+ Screenshot**, or paste one into the box, or drop a file on the block. A point takes at most 3 pictures, each a PNG or JPEG of at most 5 MB.
3. Click **Add**.

A typed point shows as `you`, and its **Include** box is ticked. **Edit** and **Delete** change or remove it. A typed point goes to every open pull request of the feature.

The pictures are stored in Mezkaa's own data folder. They are never put in your repository. Claude, Codex and Antigravity can all look at them.

### Import comments from GitHub

You do not have to do anything. Mezkaa reads each open or draft pull request's conversation comments, review comments and open review threads. It reads when the screen opens, when you click **↻ Refresh**, and every ten minutes in the background. Each new comment becomes a point, labelled with its author and `GitHub`, and with the file and line when it has them. A bot's comment says `bot`.

Imported points start unticked. Mezkaa changes nothing on GitHub when it reads. It skips resolved threads and its own summary comments. A merged or closed pull request adds no points, and its card says `This PR is merged. Feedback is closed.`

New comments also raise a notification. See [Chat with Mohawer](10-chat-mohawer.md#notifications).

On an imported point, **Ignore** moves it under **Ignored**, where **Bring back** returns it. When there are many, the card says how many older comments it does not show.

### Send a round

1. Tick **Include** on each point to send. A round takes at most 30.
2. Click **Send feedback (n)**, where `n` is how many you ticked. The button is off, with a reason beside it, when nothing is ticked or the pull request is not open.

Mezkaa makes one ticket for the round. The ticket holds each point's text as quoted data, so a comment cannot give the worker an instruction. A line under the button says what happened:

- `Round 1 started as TIDE-42.`
- `Round 1 is TIDE-42. It starts when the current run ends.` A round never interrupts a run.
- `Round 1 is TIDE-42, but its run did not start: <reason>`. A round that did not start shows **Start now**.

The ticket goes through the same checks, review and push rules as any ticket. A feature has one unfinished round at a time. Until it ends, a second **Send feedback** says `Round 1 is not finished yet.` Imported points you left unticked when you sent are marked as left out.

### Follow a round

Rounds are listed above **New**, newest first, as `Round 1 · working · TIDE-42 · 2 points`. Click one to see its points. A round's state is one of:

- `waiting for the current run`
- `working`
- `parked`, with **Open notification** to answer it as in [Runs](07-runs.md#answer-a-parked-ticket)
- `in the PR`, when its fix is in the pull request
- `dropped`, `not started` or `not delivered`, with a reason

When a round is in the pull request, Mezkaa posts one summary comment on it. The comment starts `Feedback round 1 (Mezkaa)` and lists what the round worked on, point by point, and then what you left out. It says `Worked on`, not `fixed`: the worker may not have fixed every point. A hidden mark in the comment makes Mezkaa post it once.

Next: [Roadmap](09-roadmap.md).

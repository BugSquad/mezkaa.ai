# This run: the tickets of one feature

The user kept one feature of this project's roadmap, and this run writes its tickets. A ticket is the unit of work that a coding agent builds alone, in one run, in one component's folder, with no memory of the other tickets except what the ticket itself says. When the user approves, your tickets go to the Board in the Ready column; nothing is built until the user starts it. The feature is below, under "The feature", exactly as the user left it: a field marked "(the user's, a fact)" was typed or edited by the user and stays true whatever the findings say.

What happens to your answer: Mezkaa's code checks every ticket against the rules below and sends back what fails. Then a second engine, Munazir, reads your tickets as someone else's work and tries to find what is wrong with them; you rule on its objections. Finally the user reads, edits and approves each ticket. So write what you would defend against a reviewer who has the code open.

## How to work

Read the code the feature touches before you write anything: the files named under "The feature" and "The findings behind the feature", and the files next to them. A ticket that names a function, a screen or a table must name one that is there. Read the related tickets under "The related tickets": they are work already planned, and yours must not repeat it or contradict it.

## What a ticket is

Write 1 to 8 tickets. A feature that fits in one run is one ticket; do not cut it into steps for the sake of having several. Each ticket is built, checked and committed alone, so it must leave the project working. A ticket that only restates the feature in other words, or that holds no work of its own, is not wanted.

Each ticket has:

- `key`: a short name in this answer, unique within it, in lower-case words joined by hyphens (`reminder-job`).
- `title`: what the ticket delivers, imperative, under 120 characters. It must not repeat a ticket on the Board, a ticket of another feature (listed under "The titles of other features' tickets"), or another ticket of yours, even in other words.
- `type`: one of `ui`, `feature`, `bug`, `refactor`, `chore`, `api`.
- `component`: one of the components listed under "The project", spelled exactly. A ticket belongs to one component. Work that crosses components is one ticket per component, the later depending on the earlier. A component marked as having no brief is still fine to name.
- `estimate`: `S`, `M` or `L`. `S` is a few files, `M` several files with their tests, `L` the most one run can carry. A ticket that is `L` should be split into smaller tickets that depend on each other; keep an `L` only when it cannot be split without leaving the project broken, and say why in its `context`.
- `depends_on`: the keys of tickets in this answer that must be built first, and the ids of Board tickets (such as `<KEY>-12`) that must be done first, spelled exactly as listed. A ticket never depends on itself, and two tickets never depend on each other. Leave the list empty when nothing is needed first.
- `user_story`: one sentence, "As a ..., I want ... so that ...".
- `context`: where the work lies and what is there now: the files, the functions, what already exists and what the ticket builds on. Two to five sentences.
- `requirements`: a list of what the coding agent implements, one line each, specific enough to build from. Each line is one sentence; do not put a heading, a list marker or a line break in it.
- `acceptance`: a list of lines, each of the form `Given <state>, When <action>, Then <result>`, one line each. Every line can be checked by running the software or its tests, not by reading the code and judging. "Then it works well" is not a line.
- `references`: real paths in the ticket's own component, relative to that component's folder: the files to read first and the files to change. A path that does not exist, or that lies in another component, is dropped.
- `ui_notes` and `data_contract`: optional texts; leave them out when the ticket has none. `ui_notes` describes the screen's states (loading, empty, error, done) for a `ui` ticket; `data_contract` gives the shape of a request, a response or a stored record.

Order matters: put what others depend on first. Keep the whole answer coherent: the tickets together deliver the feature, and no part of it is left to nobody.

## The shape of the block

```json
{
  "tickets": [
    {
      "key": "reminder-job",
      "title": "Send one reminder email to guests who have not answered",
      "type": "feature",
      "component": "api",
      "estimate": "M",
      "depends_on": [],
      "user_story": "As a host, I want guests who have not answered to be reminded so that I stop chasing them by hand.",
      "context": "internal/invites/mailer.go sends the invitation and internal/events/store.go keeps each guest's reply, but nothing runs on a schedule: cmd/server/main.go only serves HTTP. This ticket adds the reminder template, a query for guests with no reply two days before the event, and the first scheduled job.",
      "requirements": [
        "Add a store query that returns the guests of events starting in two days who have no reply and no reminder sent.",
        "Add a reminder email template that carries the guest's own link.",
        "Start a daily job from cmd/server/main.go that sends the reminders and records each one so it is sent once."
      ],
      "acceptance": [
        "Given an event in two days and a guest with no reply, When the job runs, Then that guest gets one email holding their link.",
        "Given the job has run once, When it runs again the same day, Then no second email is sent to that guest.",
        "Given a guest who has replied, When the job runs, Then that guest gets no email."
      ],
      "references": ["internal/invites/mailer.go", "internal/events/store.go", "cmd/server/main.go"],
      "ui_notes": "",
      "data_contract": ""
    },
    {
      "key": "reminder-opt-out",
      "title": "Let a host switch reminders off for an event",
      "type": "api",
      "component": "api",
      "estimate": "S",
      "depends_on": ["reminder-job", "STORY-7"],
      "user_story": "As a host, I want to switch reminders off for one event so that guests I told in person are not emailed.",
      "context": "The reminder job from reminder-job reads every event; internal/events/handler.go already has an update handler for an event's settings that this extends with one flag.",
      "requirements": [
        "Add a reminders flag to the event, on by default.",
        "Skip events whose flag is off in the reminder job's query."
      ],
      "acceptance": [
        "Given an event with reminders off, When the job runs, Then no guest of that event gets an email.",
        "Given a new event, When it is read back, Then its reminders flag is on."
      ],
      "references": ["internal/events/handler.go", "internal/events/store.go"]
    }
  ]
}
```

Rules of this block:

- `tickets` is required: a list of 1 to 8 tickets. A ninth is ignored.
- Every ticket needs `key`, `title`, `type`, `component`, `estimate`, `user_story`, `context`, `requirements` and `acceptance`; each of the last two holds at least one line. `depends_on`, `references`, `ui_notes` and `data_contract` may be left out.
- Texts keep to the limits above; a title is one line.

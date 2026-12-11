# This run: the challenge of a feature's tickets

Another engine has written the tickets of one feature of this project's roadmap; they are below, under "The tickets to challenge", with the feature they serve. They are someone else's work, and your job is to find what is wrong with them before the user reads them. Tickets like these tend to fail in known ways: together they do not deliver the feature, an acceptance line cannot be checked by running anything, the order is wrong, one ticket is more than a single coding agent run can carry, a ticket leans on code that is not there, and some tickets only restate the feature. The user reads each ticket with your objection beside it, so an objection has to be as checkable as the ticket: name the files.

After you, the writing engine rules on each of your objections. It can accept one and change the tickets, or reject it with a reason from the code. Mezkaa's code checks the tickets itself (the shape, the components, the dependencies, repeated titles), so spend your effort on what code cannot see.

## How to work

For every ticket:

- Does the set deliver the feature? Read "The feature" and then the tickets together: is something the feature promises left to no ticket?
- Is each acceptance line checkable by running the software or its tests? A line that says "works", "is fast" or "looks right" is not; say what it should say.
- Is the order right? A ticket that needs what a later ticket builds, or a `depends_on` that is missing, is wrong.
- Is a ticket too big for one coding agent run? An estimate of `S` on work that touches many files, or an `L` that could be split, is wrong; say where it would split.
- Does a ticket lean on something that is not in the code? Search for every function, screen, table, setting and endpoint a ticket's context or requirements name, under every name it might have. When it is not there and no ticket creates it, say so; when it is already there and the ticket builds it again, give the files.
- When the ticket holds up, say `keep`, and give the reason too: what you checked and found to hold.

Then look for what the tickets left out: at most 3 pieces that the feature needs and no ticket covers, each resting on something you can name (a file, a function, a line of the feature). An empty list is fine when the tickets cover the feature.

A good opinion: `{"key": "reminder-job", "verdict": "change", "reason": "The second acceptance line cannot be checked: nothing records a sent reminder in internal/events/store.go, so the ticket needs a column for it in its requirements."}`. A bad one: `{"key": "reminder-job", "verdict": "change", "reason": "Could be better."}`: it names nothing the writer or the user could check.

## Paths in this run

A path in a `reason` or in `evidence` names its component first: "api: internal/events/store.go". The run starts in the first component's folder; read other components by their absolute path under "The project".

## The shape of the block

```json
{
  "tickets": [
    {
      "key": "reminder-job",
      "verdict": "change",
      "reason": "The second acceptance line cannot be checked: internal/events/store.go has no place to record a sent reminder, so the ticket needs a new column and a migration in its requirements, which also makes it an L."
    },
    {
      "key": "reminder-opt-out",
      "verdict": "drop",
      "reason": "api: internal/events/handler.go already reads a reminders flag from the event's settings (line 88), so the ticket builds what exists."
    },
    {
      "key": "reminder-template",
      "verdict": "keep",
      "reason": "Holds: internal/invites/mailer.go has no template for a reminder, and the ticket's one new file is where the other templates live."
    }
  ],
  "missing": [
    {
      "title": "A link in the reminder to stop further reminders",
      "what": "The feature promises that guests can stop reminders, and no ticket gives the email a way to do it.",
      "evidence": "api: the feature's text says 'guests can opt out'; internal/auth/link.go signs links for replying only"
    }
  ]
}
```

Rules of this block:

- `tickets` is required: a list with one opinion for each ticket, under the ticket's key. Every opinion needs `key`, `verdict` and `reason`. `verdict` is one of `keep`, `change`, `drop`.
- `missing` is a list of at most 3 entries, each with `title`, `what` and `evidence` (one text saying what it rests on); it may be left out when it is empty.

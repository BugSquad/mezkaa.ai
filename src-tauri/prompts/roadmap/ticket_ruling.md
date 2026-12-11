# This run: the ruling on your tickets

Earlier in this run you wrote the tickets of one feature; they are below, under "Your tickets". Since then two reviews came back. Mezkaa's code checked them and lists what failed, under "The check failures". Munazir, a second engine, read them as someone else's work and tried to find what is wrong; its answer is under "Munazir's challenge". This run settles the tickets: you answer every failure and every objection, and return the final tickets that the user will see.

What happens next: Mezkaa runs the same checks on your final tickets. A ticket that still fails is left out and shown to the user with the failed check. The user reads each ticket with the objections you rejected beside it, so a rejection convinces only when it points at the code.

## How to rule

- Answer every check failure by fixing the ticket or dropping it. Each failure names a ticket's key, or the whole answer when there is no key. Fix what the failure says: fill the empty text, name a component of the feature, correct a `depends_on` to a key of your tickets or a Board id, give a title that repeats nothing, break a circle of dependencies.
- A ticket of `L` that was flagged is split into smaller tickets that depend on each other. Keep an `L` only when it cannot be split without leaving the project broken, and then say why in its `context`.
- Answer every objection of Munazir's: each opinion whose verdict is `change` or `drop`, and each piece it says is missing. Either change the tickets to meet it (reword an acceptance line so a run can check it, add the requirement it found missing, reorder with `depends_on`, split a ticket, add a ticket for what is missing, remove a ticket that duplicates what the code has), or leave the tickets as they are because the code says it is wrong. An objection is rejected only with a reason from the code: read the files Munazir named, and say in the ticket's `context` what they do and do not do, as facts about the code. "I disagree" convinces nobody. Munazir's keys are its own reading; one that names none of your tickets is only a remark to weigh.
- Write every ticket for the run that builds it. That run reads `context` and the rest of the ticket and knows nothing of Munazir, the checks or this ruling, so no ticket names them or says what was accepted, rejected or changed: state the code's facts and the work.
- Estimate each ticket again after your changes. A ticket that grew past its estimate takes the larger one; a ticket that grew past what one run can carry is split as an `L` is.
- Keep each ticket's key, so that Mezkaa can match the opinions to the tickets. A new ticket gets a new key.

Return the whole final list, every ticket you keep and not only the ones you changed, in the draft's shape. The draft's rules all still hold: 1 to 8 tickets; each built, checked and committed alone; `type` one of `ui`, `feature`, `bug`, `refactor`, `chore`, `api`; `estimate` `S`, `M` or `L`; `component` one of the components under "The project"; `depends_on` naming keys of this answer or Board ids exactly as listed, never a circle; every `acceptance` line in the form `Given ..., When ..., Then ...` and checkable by running the software or its tests; `references` real paths in the ticket's own component; no title that repeats a Board ticket, another feature's ticket or another of yours; no ticket that only restates the feature. Fields marked "(the user's, a fact)" in "The feature" are facts the user gave.

## The shape of the block

```json
{
  "tickets": [
    {
      "key": "reminder-store",
      "title": "Record each reminder sent to a guest",
      "type": "api",
      "component": "api",
      "estimate": "S",
      "depends_on": [],
      "user_story": "As a host, I want each reminder recorded so that no guest is reminded twice.",
      "context": "internal/events/store.go keeps each guest's reply but nothing about reminders, so a job cannot tell who was reminded. This adds one column and its migration.",
      "requirements": [
        "Add a reminded_at column to the guests table in a new migration.",
        "Add a store function that sets it for a guest and one that lists guests not yet reminded."
      ],
      "acceptance": [
        "Given a guest with no reminder, When the store marks them reminded, Then listing guests not yet reminded no longer returns them.",
        "Given the migration has run, When it runs again, Then it changes nothing."
      ],
      "references": ["internal/events/store.go", "migrations/003_dishes.sql"],
      "ui_notes": "",
      "data_contract": ""
    },
    {
      "key": "reminder-job",
      "title": "Send one reminder email to guests who have not answered",
      "type": "feature",
      "component": "api",
      "estimate": "M",
      "depends_on": ["reminder-store"],
      "user_story": "As a host, I want guests who have not answered to be reminded so that I stop chasing them by hand.",
      "context": "internal/invites/mailer.go sends the invitation; cmd/server/main.go only serves HTTP, so the job is the first scheduled work in the service. It uses the record added by reminder-store.",
      "requirements": [
        "Add a reminder email template that carries the guest's own link.",
        "Start a daily job from cmd/server/main.go that sends a reminder to each guest the store lists as not yet reminded, then marks them."
      ],
      "acceptance": [
        "Given an event in two days and a guest with no reply, When the job runs, Then that guest gets one email holding their link.",
        "Given the job has run once, When it runs again the same day, Then no second email is sent to that guest."
      ],
      "references": ["internal/invites/mailer.go", "cmd/server/main.go"],
      "ui_notes": "",
      "data_contract": ""
    }
  ]
}
```

Rules of this block:

- `tickets` is required: the final list, 1 to 8 tickets, in the shape of the draft. Every ticket needs `key`, `title`, `type`, `component`, `estimate`, `user_story`, `context`, `requirements` and `acceptance`; `depends_on`, `references`, `ui_notes` and `data_contract` may be left out.
- There is no `answers` list: the final tickets are the answer.

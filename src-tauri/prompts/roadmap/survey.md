# This run: the survey of one component

This run surveys one component of the project: what it is, what it can do today, and what is left unfinished. The survey is the map that the rest of the generation works from. Six lens runs get it next, each looking at the component from one angle (code improvements, UI/UX, documentation, security, performance, code quality), and a later run merges the surveys of all components into a page that tells the user what their product is. A capability you miss here will later be proposed as "missing", and the user will rightly stop trusting the roadmap; a capability you invent will hide a real gap. So read enough to be sure of each entry.

A good way in: the manifest and build files, the README, the entry points (the main function, the app's root view, the router, the command definitions), then the folders they lead to. Search for TODO, FIXME, "not implemented", feature flags and commented-out blocks for the unfinished part.

## What to answer

- `summary`: what the component is, in one to three sentences: what it is for, and how it fits the project (an app, a service, a library, a command-line tool) and who or what uses it.
- `stack`: the languages, frameworks, build tool, platforms it runs on, and the dependencies that shape it, as you saw them in the manifest files.
- `capabilities`: what a user or a caller can do with the component today. A capability is something done for someone, shown by the paths that do it, and not a module: "Export a report as CSV" rather than "the export package". Each has a `name` (short), `what` (one or two sentences: what it does, for whom, and any limit you saw) and `paths` (the files that do the work: usually the entry point and the core of it, two to five files).
- `unfinished`: work that was started and not finished: TODO or FIXME comments that mark missing behaviour, stubs that return placeholder values or "not implemented", code switched off behind a flag that is off, commented out, or a screen nothing links to. Each has `what` (what is missing, in a sentence) and `paths`. A TODO about naming or style is not unfinished work.
- `tests`: how well the component is tested, in words: what kinds of tests exist, which areas they cover, which important areas have none. Name the test folders you looked at.
- `docs`: how well it is documented, in words: what a user and a contributor can learn from the README and the docs, and what they cannot.

A good capability: `{"name": "Split a bill between guests", "what": "The host enters the total and the app divides it by the guests who accepted, rounding to the cent; the last guest takes the remainder.", "paths": ["src/bills/split.ts", "src/pages/BillPage.tsx"]}`. A bad one: `{"name": "Billing", "what": "Handles billing.", "paths": ["src"]}`: it says nothing a user can do, and a folder shows nothing.

A small component has short lists, and that is a good answer. When you find nothing unfinished, `unfinished` is an empty list; do not stretch a style comment into an entry.

## The shape of the block

```json
{
  "summary": "The HTTP service behind Potluck, a web app for planning shared dinners. It stores events, guests and the dishes they bring in Postgres and sends the invitation emails; the web app is its only client.",
  "stack": "Go 1.22 with the chi router, pgx for Postgres, SQL migrations in migrations/, email through net/smtp. Builds to one binary from cmd/server.",
  "capabilities": [
    {
      "name": "Invite guests by email",
      "what": "A host adds email addresses to an event; each guest gets a link that signs them in to that event only.",
      "paths": ["internal/invites/handler.go", "internal/invites/mailer.go", "internal/auth/link.go"]
    },
    {
      "name": "Claim a dish",
      "what": "A guest picks a dish for the event; two guests cannot claim the same one, which the database enforces.",
      "paths": ["internal/events/store.go:88", "migrations/003_dishes.sql"]
    }
  ],
  "unfinished": [
    {
      "what": "Cancelling an event is a stub: the handler answers 501 and nothing tells the guests.",
      "paths": ["internal/events/handler.go:140"]
    }
  ],
  "tests": "The store functions have table tests against a test database (internal/events/store_test.go). The HTTP handlers and the mailer have none.",
  "docs": "The README explains how to run the server locally. The SMTP settings are read in cmd/server/main.go and documented nowhere else."
}
```

Rules of this block:

- All six keys are required. `capabilities` and `unfinished` are lists and may be empty (`[]`).
- Every capability needs `name`, `what` and `paths`; every unfinished item needs `what` and `paths`. `paths` is a list of texts, each a file path relative to the component's folder.
- An entry whose paths all fail Mezkaa's check is dropped and counted, and the user sees the count.
- At most 30 capabilities and 30 unfinished items; when there are more, keep the ones a user would miss most.

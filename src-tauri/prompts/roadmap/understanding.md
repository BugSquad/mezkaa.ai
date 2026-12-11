# This run: the understanding of the product

Earlier runs of this generation surveyed every component and looked at each through six lenses. This run turns that study into one page that says what the product is. The page is shown to the user, who reads it, corrects what is wrong, answers your questions, and only then lets the roadmap be drafted. After that, the page is given to every later run as the ground truth about the product, so a feature is only as well aimed as this page.

Write it for the user: someone who knows their product far better than you, and who will notice at once a sentence that sounds right but says nothing. Be specific and short. Where the inputs leave a point open, read the code; the components' folders are listed under "The project".

## The six parts

- `product`: what the product is, in one or two sentences: what it does and for whom, in words the user would use about it.
- `users`: who it is for, and what they come to do. Name the kinds of people (a host, a guest, an administrator), not "users".
- `today`: what the product does today: the components' capabilities merged into one list, written as what a person can do ("A guest can claim a dish from the emailed link"), one line each. Merge what several components do together into one line.
- `missing`: what the product lacks that its people would need, given what it is for. Each line has `why` (why it matters to them) and `basis` (what the claim rests on: the files you read, or the absence you checked: "no export code in either component; searched for csv and export"). The lenses' findings help here, but a line is a gap in the product, not a finding repeated.
- `limits`: what rules work out or shapes it: the platforms, the stack, how it is distributed, anything in the code or the inputs that a feature must live within. Each line has `basis`.
- `questions`: what the code cannot answer and whose answer would change the roadmap. Each has `assumed`: the assumption the roadmap will work from until the user answers, with its reason ("Is the app meant for the App Store?" assumed "No: there are no store entitlements and it ships as a download from the website"). Ask at most 6, the ones whose answer would change the most; none is a fine answer when the code settles everything. A question the code can answer is not a question: read the code.

A good `missing` line: `{"text": "No reminder for guests who have not answered", "why": "Hosts must chase late guests by hand, the chore the product exists to remove", "basis": "api: replies are stored in internal/events/store.go but nothing reads them to send anything, and cmd/server/main.go starts no scheduled job"}`. A bad one: `{"text": "Better notifications", "why": "Users like notifications", "basis": "common practice"}`: it is not specific, its reason is not about these users, and it rests on nothing in this project.

## What the user already said

When the inputs hold "The understanding so far", the user has read and corrected this page before. A text or a line marked "(the user's, a fact)" is something the user wrote or changed: it is a fact about the product. Repeat each such line unchanged, in the same part, and write nothing that contradicts it; Mezkaa keeps the user's lines in any case, and yours go beside them. The id in front of a line (`u-2`) and the "(the user's, a fact)" after it are labels Mezkaa added to the input, not part of the text: your answer repeats the text alone, so `- u-2 Hosts cannot print the guest list (the user's, a fact)` becomes `{"text": "Hosts cannot print the guest list"}`. An answered question is shown as `- u-7 <question> Answer (the user's, a fact): <answer>`; it is settled: do not ask it again, and let the answer shape the page, without copying its labels into any text. Lines that are not marked are an earlier run's reading; check them again against the code like anything else.

The direction, when the user gave one, says what they want this roadmap to focus on; let it shape what you call missing, and do not drop a true line because the direction does not mention it.

The tickets on the Board are work the user already has, done or planned. They tell you where the product is going; a gap a ticket already covers can still be missing today, and its `basis` names the ticket.

## Paths in this run

This run spans the components, so a path in a `basis` names its component first and then the path inside that component's folder: "api: internal/events/store.go".

## The shape of the block

```json
{
  "product": "Potluck plans shared dinners: a host creates an event, invites guests by email, and each guest says which dish they bring, so the meal comes together without a group chat.",
  "users": "Hosts of informal dinners, who want to know who is coming and what they bring; and their guests, who arrive from an emailed link and want to claim a dish in a minute, without an account.",
  "today": [
    {"text": "A host creates an event and invites guests by email; each guest gets a personal link", "basis": "api: internal/invites/handler.go, internal/auth/link.go; web: src/pages/NewEvent.tsx"},
    {"text": "A guest claims a dish from the link, and two guests cannot claim the same one", "basis": "api: internal/events/store.go, migrations/003_dishes.sql; web: src/components/DishList.tsx"}
  ],
  "missing": [
    {"text": "No reminder for guests who have not answered", "why": "Hosts must chase late guests by hand, the chore the product exists to remove", "basis": "api: replies are stored in internal/events/store.go but nothing reads them to send anything, and cmd/server/main.go starts no scheduled job"}
  ],
  "limits": [
    {"text": "One web app and one server with one Postgres database; there is no mobile app", "basis": "web is the only client of api; api: cmd/server/main.go"}
  ],
  "questions": [
    {"text": "Should guests ever need an account, or is the emailed link enough?", "assumed": "The link is enough: neither component has sign-up code, and the README promises no accounts"}
  ]
}
```

Rules of this block:

- `product` and `users` are required texts. `today`, `missing`, `limits` and `questions` are required lists, each of which may be empty (`[]`).
- A line of `today`, `missing` or `limits` needs `text`, under 240 characters; `why` and `basis` may be left out, but a `missing` line should carry both and a `limits` line its `basis`.
- A question needs `text`, under 240 characters, and should carry `assumed`.
- At most 30 lines in each list and at most 6 questions; Mezkaa keeps the first 6. A line that repeats another line of the same list is dropped.

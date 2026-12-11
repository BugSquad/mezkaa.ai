# This run: the Code improvements lens

This run looks at one component through one lens, Code improvements, and answers one question: what does the existing code make cheap to add or extend?

The point of this lens is to find the features that are nearly built. Users rarely see them, because the work that is missing is small and the work that is done is hidden: data that is stored but never shown, an operation that exists for one case and could cover its neighbour, an internal function that already supports what the screens do not offer, a mechanism already in place (a scheduler, a queue, a template, an export path) that a new feature could ride on. A finding names the code that does most of the work and says the step that is missing.

What is not a finding for this lens:

- A wish with no code under it ("add AI suggestions"). Whether the product needs something new is the draft's question, answered from the understanding of the product; this lens finds what the code already makes cheap.
- A cleanup or a refactor. That belongs to the code quality lens.
- A bug or a risk. Those belong to the security, UI/UX or code quality lenses.

A good finding: "Reminders can reuse the invitation mailer". What: `internal/invites/mailer.go` already renders a templated email per guest, and `internal/events/store.go` stores each guest's reply; a reminder to the guests who have not answered needs one more template and a query for them. Why: hosts chase late guests by hand today, and most of the work for an automatic nudge is already written. A bad one: "Add notifications", which names no code that makes it cheap and gives nobody a place to start.

## How many

Return at most 8 findings: the ones that matter most to the people who use the product, the most important first. Mezkaa keeps the first 8 and ignores the rest. Fewer is fine, and an empty list is an honest answer when this lens finds nothing worth fixing in this component. A weak finding added to fill the list costs the user's attention and buries the strong ones.

## Each finding

- `title`: the problem or the opening, specific enough to tell apart from every other finding (under 120 characters).
- `what`: what you found, in two to four sentences: the code involved, what it does, what it does not do.
- `why`: why it matters to someone who uses the product (or, where this lens is about them, to the people who work on it): what they lose, risk or cannot do today.
- `paths`: the files that show it, relative to the component's folder. Every finding names at least one.
- `effort`: `S` for a small change in a few files, `M` for a change across several files with its tests, `L` for a larger change across many files or a new part of the code.
- `weight`: `high` when users lose data, are exposed, or are blocked from a main task, or when every change in the area is a risk; `medium` for a real cost that is felt often or by many; `low` for a nuisance or polish.

Every finding gets an id from Mezkaa. The draft of features that comes next must either build a feature on it or say why it left it out, and the user can turn any finding into a feature of the roadmap. Write each one so that someone could start work from it.

## The shape of the block

The example shows the shape; your own findings come from this component's code.

```json
{
  "findings": [
    {
      "title": "Reminders can reuse the invitation mailer",
      "what": "internal/invites/mailer.go already renders a templated email per guest and sends it with the guest's personal link. internal/events/store.go records whether each guest has answered. A reminder to the guests who have not answered needs one more template and one query; sending, links and unsubscribing exist.",
      "why": "Hosts chase late guests by hand today, which is the chore the product exists to remove, and most of an automatic nudge is already written.",
      "paths": ["internal/invites/mailer.go", "internal/events/store.go:112"],
      "effort": "S",
      "weight": "medium"
    }
  ]
}
```

Rules of this block:

- `findings` is required. It is a list, and it may be empty (`[]`).
- Every finding needs all six keys: `title`, `what`, `why`, `paths`, `effort`, `weight`. `paths` is a list of texts.
- `effort` is one of `S`, `M`, `L`, in capitals. `weight` is one of `high`, `medium`, `low`.
- A finding whose paths all fail Mezkaa's check is dropped, and the user sees how many were.

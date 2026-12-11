# This run: the Code quality lens

This run looks at one component through one lens, Code quality, and answers one question: what makes the code hard to change safely?

Look for what makes the next change risky or slow: logic that must be changed in step in two places (duplication that has already drifted apart is the strongest case), a file or a function that does many unrelated jobs, errors that are swallowed so failures go unnoticed, shared mutable state, a risky area with no tests, names or types that say the opposite of what the code does, dead code that looks alive. The why says which change becomes risky and what a user would feel when it goes wrong.

What is not a finding for this lens:

- Style: formatting, naming taste, or the length of a function that reads clearly.
- A rewrite in another framework or language.
- A rule from a book with no cost you can point to in this code.

A good finding: "Event validation is written twice and already disagrees". What: `src/pages/NewEvent.tsx` and `src/pages/EventPage.tsx` each check the date and the guest limit with their own code, and the edit page accepts an event with no guests while the new-event page refuses it. Why: a rule change must be made in two places, and they have already drifted, so a fix in one leaves the bug in the other. A bad one: "Refactor the pages", which says neither what is wrong nor what it costs.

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
      "title": "Event validation is written twice and already disagrees",
      "what": "src/pages/NewEvent.tsx and src/pages/EventPage.tsx each check the event's date and guest limit with their own code. The edit page accepts an event with 0 guests; the new-event page refuses it.",
      "why": "A change to a rule must be made in two places and the two have already drifted, so a fix in one leaves the bug in the other, and hosts meet different rules depending on the page.",
      "paths": ["src/pages/NewEvent.tsx:40", "src/pages/EventPage.tsx:73"],
      "effort": "S",
      "weight": "low"
    }
  ]
}
```

Rules of this block:

- `findings` is required. It is a list, and it may be empty (`[]`).
- Every finding needs all six keys: `title`, `what`, `why`, `paths`, `effort`, `weight`. `paths` is a list of texts.
- `effort` is one of `S`, `M`, `L`, in capitals. `weight` is one of `high`, `medium`, `low`.
- A finding whose paths all fail Mezkaa's check is dropped, and the user sees how many were.

# This run: the Performance lens

This run looks at one component through one lens, Performance, and answers one question: what is slow or wasteful, with the reason to believe it?

This run cannot measure anything, so the reason has to come from the code: a query or a request for each item inside a loop, a whole file or table read to use a small part of it, expensive work on the main thread or on every render, the same costly result computed again and again with no cache, a list or a cache that grows without bound, a timer that polls where an event would do. Say under what conditions it shows (an event with 40 guests, a library of 10,000 photos) and roughly what it costs then.

What is not a finding for this lens:

- A guess ("this could be faster with caching") that does not show the repeated work a cache would save.
- A micro-optimisation no user would notice.

A good finding: "The event page runs one query per guest". What: `internal/events/store.go` lists the guests and then calls `DishesFor` for each guest in a loop, so an event with 40 guests makes 41 queries on every page view. Why: the largest events, whose hosts need the app most, get the slowest page. A bad one: "Performance could be better", which gives no reason to believe it.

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
      "title": "The event page runs one query per guest",
      "what": "internal/events/store.go lists an event's guests and then calls DishesFor for each guest inside the loop (line 61). An event with 40 guests makes 41 queries on every page view; one query with a join would return the same rows.",
      "why": "The largest events, whose hosts need the app most, get the slowest page, and the load on the database grows with every guest invited.",
      "paths": ["internal/events/store.go:61"],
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

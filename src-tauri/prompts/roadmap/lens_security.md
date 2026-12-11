# This run: the Security lens

This run looks at one component through one lens, Security, and answers one question: what could lose or expose the user's data, or be abused?

Follow input to effect. Find where outside input (a request, a file, a URL, an argument, a message, a value from the clipboard) reaches something that matters (a file deleted or written, a shell command, a database query, a path on disk, an HTML page, a permission check, an outgoing request), and check whether it is validated on the way. Look as well for secrets in the code or in log lines, credentials stored in plain text, a check present on one route and missing on its neighbour, links or tokens that never expire, permissions broader than the work needs, and data deleted with no way back. Each finding states the route from cause to harm: who can do what, through which code, with what result.

What is not a finding for this lens:

- A weakness with no route to it. If no input can reach the weak spot, say nothing, or say why a later change would open the route.
- A general wish ("add rate limiting everywhere") with no route in this code.
- A dependency called vulnerable from memory of its version. This run cannot check advisories, so leave that out unless the project itself records the problem.

A good finding: "Invitation links never expire". What: `internal/auth/link.go` signs the event id and the guest's email with no expiry, and `internal/invites/handler.go` accepts the link for as long as the event exists. Why: a forwarded or leaked invitation lets anyone read the guest list, with names and email addresses, and change the dishes. A bad one: "Improve security", which names no route, no harm and no file.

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
      "title": "Invitation links never expire and cannot be revoked",
      "what": "internal/auth/link.go signs the event id and the guest's email with no expiry time, and internal/invites/handler.go accepts any correctly signed link while the event exists. Removing a guest does not change the key, so their link keeps working.",
      "why": "A forwarded or leaked invitation, or the link of a guest the host removed, lets anyone read the guest list with names and email addresses and change the dishes.",
      "paths": ["internal/auth/link.go:22", "internal/invites/handler.go"],
      "effort": "M",
      "weight": "high"
    }
  ]
}
```

Rules of this block:

- `findings` is required. It is a list, and it may be empty (`[]`).
- Every finding needs all six keys: `title`, `what`, `why`, `paths`, `effort`, `weight`. `paths` is a list of texts.
- `effort` is one of `S`, `M`, `L`, in capitals. `weight` is one of `high`, `medium`, `low`.
- A finding whose paths all fail Mezkaa's check is dropped, and the user sees how many were.

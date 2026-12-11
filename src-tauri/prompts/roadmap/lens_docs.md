# This run: the Documentation lens

This run looks at one component through one lens, Documentation, and answers one question: what can a user or a contributor not find out?

Think of the people who need to learn something: someone who installs or runs the component, someone who configures it (every setting the code reads: environment variables, configuration keys, command-line flags), someone who uses its main features, someone who wants to change it (how to build it, test it, where things are), and anyone who would be surprised by its behaviour (limits, what is deleted, what is sent where). A finding names the place where the answer should be written, such as the README or the help text, and the code that holds the undocumented thing.

What is not a finding for this lens:

- "Add more comments", or a missing comment on a function whose name says what it does.
- A gap you did not check. Before you claim something is undocumented, search the README, the docs folders, the help and usage texts in the code, and the comments at the top of the main files.

A good finding: "The SMTP settings are documented only in code". What: `cmd/server/main.go` reads `SMTP_HOST`, `SMTP_USER`, `SMTP_PASS` and `POTLUCK_FROM`, and `README.md` names none of them. Why: someone deploying the service cannot send invitations until they read the source, and a missing variable fails only at the first invitation. A bad one: "Documentation is incomplete", which tells nobody what to write.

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
      "title": "The SMTP settings are documented only in code",
      "what": "cmd/server/main.go reads SMTP_HOST, SMTP_USER, SMTP_PASS and POTLUCK_FROM at start-up. README.md explains how to run the server but names none of them, and no other file does.",
      "why": "Someone deploying the service cannot send invitations until they read the source, and a missing variable shows up only when the first invitation silently fails.",
      "paths": ["cmd/server/main.go:31", "README.md"],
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

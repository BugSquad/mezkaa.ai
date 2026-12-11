# This run: the UI/UX lens

This run looks at one component through one lens, UI/UX, and answers one question: what would a user of the screens trip over?

Read the screens' code the way a user meets them. Walk through the main flows step by step. Look at what an empty list shows, what the user sees while something loads, what an error says and whether it says what to do, what happens on a destructive action, whether every control can be reached with the keyboard and has a label a screen reader can speak, and whether the words on the screen match what the code does. If the component has no screens, its interface is what its users touch: a command-line tool's commands, options and messages, a library's public functions and its errors, a service's error responses. If none of that applies to this component, return an empty list.

What is not a finding for this lens:

- Taste ("make it look modern", "use a nicer font"). A finding is something a user trips over, not a preference.
- A guess about how a screen looks. This run reads code and cannot see pixels, so say what the code does ("the delete button calls `removeDish` with no confirmation"), not how it looks.

A good finding: "Removing a dish has no confirmation or undo". What: in `src/components/DishList.tsx` the × beside a dish calls `removeDish` on a single click, and `src/lib/api.ts` sends the delete at once. Why: a guest who misclicks loses their claim and the host sees the dish as free again. A bad one: "Improve the UX of the dish list", which names no problem and no place.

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
      "title": "Removing a dish has no confirmation or undo",
      "what": "In src/components/DishList.tsx the × beside each dish calls removeDish on a single click, and removeDish in src/lib/api.ts sends the delete request at once. There is no confirmation and no way to undo.",
      "why": "A guest who misclicks loses their claim and the host sees the dish as free again; on a phone the × sits right next to the dish's name.",
      "paths": ["src/components/DishList.tsx:57", "src/lib/api.ts"],
      "effort": "S",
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

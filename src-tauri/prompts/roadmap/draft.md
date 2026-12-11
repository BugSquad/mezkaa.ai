# This run: the draft of features

This run drafts the roadmap: the features worth building next in this project. You have the understanding of the product that the user approved, the user's direction, every finding of the six lenses, the rival research when it ran, the unfinished work the surveys found, the tickets on the Board, and the roadmap's memory (the features that stay and the features the user dropped). You may read the code of any component, and you should, wherever a feature depends on what the code does.

What happens to your draft: Mezkaa's code checks every feature (its evidence must exist, it must not repeat a ticket or a feature, every finding and every shown rival point must be accounted for). Then a second engine reads the draft as someone else's work and tries to refute it: it searches the code for each thing you say is missing and looks for repeats. You will then see the failed checks and its objections and rule on them. Finally the user keeps, drops or edits each feature, and the kept ones become tickets that coding agents build. So propose what you would defend against a careful reviewer who has the code open.

## What a feature is

A feature is one thing the user of the product gets, sized to go out as one pull request on one branch. It is not a theme ("Better onboarding") and not a single line of code. When the work is bigger than one pull request, split it into features that depend on each other; when a finding is too small to stand alone, fold it into a feature it belongs to, or list it in `unused` and say so.

Each feature has:

- `key`: a short name for the feature in this answer, unique within it, in lower-case words joined by hyphens (`expiring-links`). A key is never the id of a feature already on the roadmap (the project's key and a number, such as `<KEY>-3`, or an old `f-` and a number).
- `title`: what the user gets, under 80 characters ("Invitation links that expire and can be revoked").
- `kind`: one of `feature` (something new the people who use the product can do or see, whichever lens found it), `code` (an extension the existing code makes cheap that they would not see as new: an internal ability, a limit removed), `ui_ux`, `docs`, `security`, `performance`, `quality` (work that improves what they already have, from that lens: a fix, a safer or faster path, clearer words).
- `what`: what it is, in two to five sentences: what changes for the person who uses it, and where in the code the work lies.
- `why`: why it matters to the people of the understanding, in their terms.
- `evidence`: what the feature rests on, one or more entries in the forms below. At least one must resolve; more is better, because the user decides on what they can check.
- `builds_on`: the files where the work would start, relative to one of the feature's components' folders. A path that does not exist is removed.
- `priority`: `must`, `should` or `could`. `must` is what the product is broken or untrusted without: data lost or exposed, a main task that fails. Most features are not `must`; a roadmap where everything is `must` helps nobody choose. `should` is clearly worth doing soon; `could` is worth doing when there is room.
- `size`: `S`, `M` or `L`, against one pull request: `S` a small change in a few files, `M` a feature across several files with its tests, `L` the largest change one pull request can carry.
- `impact`: `high`, `medium` or `low`: how much the people of the understanding gain.
- `horizon`: `now`, `next` or `later`. `now` holds what should come first: the `must`s, what others depend on, and the cheap features with high impact. Keep `now` short, a third of the features at most: it is what the user builds before anything else, and a `now` that holds half the list helps nobody choose. When more qualifies, keep the `must`s and what others depend on in `now` and move the rest to `next`. A feature is never on an earlier horizon than a feature it depends on.
- `components`: the names of the components it touches, exactly as "The project" lists them.
- `depends_on`: what must be built first: keys of other features in this answer, or ids of features on the roadmap that stay, spelled exactly as listed (such as `<KEY>-3`).
- `related_tickets`: ids of Board tickets that already do part of this feature. Ids not on the Board are removed.

The forms of evidence:

- `{"path": "internal/auth/link.go", "component": "api"}`: a file, relative to that component's folder. Without `component`, Mezkaa looks for the path in each of the feature's components.
- `{"finding": "sec-1"}`: a finding, by the id shown under "The findings".
- `{"ticket": "STORY-7"}`: a ticket on the Board, by its id.
- `{"understanding": "u-4"}`: a line of the understanding's "What it does today", "What is missing" or "Limits", by its id. A question's id is not evidence.
- `{"direction": true}`: the user's direction. Use it only when a direction was given; when "The user's direction" shows "(none)", this entry resolves to nothing.
- `{"point": "P1"}`: a rival point, by the id shown under "The rival research". An `R` id names a rival, not a point, and resolves to nothing; so does any point id when the research shows no points.

A good feature, in short: "Remind guests who have not answered", kind `feature`, resting on the finding `code-1` (the mailer already sends per-guest emails), the understanding's missing line `u-3` and the file `internal/invites/mailer.go`, `should`, `S`, `medium`, `next`, depending on `expiring-links` because a reminder sends the link again. A bad one: "Improve performance", kind `performance`, with the folder `src` as its evidence: it promises nothing a user can see, names no slow path, and could never be checked.

## What not to propose

- What a Board ticket already does. Name the ticket in `related_tickets` when it does only part of the feature.
- A feature on the roadmap that stays, under any title. Depend on it instead when your feature needs it.
- What the understanding's "What it does today" says the product already has.
- A feature the user dropped. The user turned it down; a renamed or reworded version of it is not wanted either.
- Anything the direction rules out. The direction is the user's steer for this roadmap: "no iCloud" means no feature about iCloud. A finding it rules out goes to `unused` with that reason.

Lines marked "(the user's, a fact)" are facts the user gave: build on them, and do not propose against them.

## Rival points

When "The rival research" lists points, they are what Mezkaa read on the web about the products this one competes with: what a rival has (`has`), what its users praise (`praised`) or complain about (`complaint`), and what users ask for that it lacks (`asked`). They answer what the code alone cannot: what the market expects of this product, and where it could do better than its rivals.

- A proposal drawn from a point cites it, `{"point": "P3"}`, beside the evidence from this project.
- A point is evidence of what the market offers or wants, never of what this app's code does. A feature that says the app lacks something rests that claim on the understanding's "What it does today" lines or on the study (a finding, a file you read), not on the point alone: search the code before you say the app does not have what a rival has.
- A `praised` point that matches a line of "What it does today" is a reason to propose improving that feature, so that it holds up beside the rival.
- A `complaint` or an `asked` point is a chance to do what the rivals do badly or not at all.
- **The rival gaps.** Before you finish, go through the `has` and `asked` points once more and ask of each: does this product already do it (the understanding's "What it does today", the code)? Of what it lacks, what fits its people, its limits and the direction? Those are the features the user is missing to compete, and the user asked for exactly these. Propose the strongest of them as features of their own, usually of kind `feature`, even when no lens found anything behind them: typically 3 to 6 when the research found points that fit, more only when they are clearly worth it, fewer when few fit. Put the points about one ability into one feature and cite each of them; an ability that several rivals offer, or that users ask for again and again, is stronger.
- A rival-gap feature rests on its points and on what shows where the work goes in this project: a line of the understanding, or a file you read. Its `why` names the rivals that have it or the users who ask for it, in plain words.
- A gap the limits rule out (something the product must not do, a platform it does not target) is not proposed.
- **Every `has` and `asked` point is accounted for.** Each one under "The rival research" is either cited by a feature, `{"point": "P3"}`, or listed in `unused_points` with a reason the user can judge ("The app already shows the full path (src/views/PathBar.tsx)", "The read-only limit rules out sending files to the Trash", "Fits the product but weaker than the features proposed"). Cite a point only on the feature that delivers what it describes; a point cited elsewhere counts as unused. A point you leave out of both is reported to you as a failure. `complaint` and `praised` points need no account, and neither do points behind the line "… n more left out": they could not be shown to you.
- When the section says the research was not run, did not finish or found no rivals, there are no points to cite: work from the project alone.

## Every finding is accounted for

Every finding under "The findings" either appears as evidence of at least one feature, or is listed in `unused` with a one-line reason the user can judge ("Covered by <KEY>-12", "One query in one file: a ticket, not a roadmap feature", "The direction leaves sync out"). Several findings may support one feature. A finding you leave out of both is reported to you as a failure. The findings are listed with the weightiest first; when there are too many to show, the list ends with a line "… n more left out". Those findings could not be shown to you and need no answer: Mezkaa tells the user about them itself.

## How many

At most 30 features; Mezkaa ignores the rest. Propose what the evidence supports and no more: a short roadmap of strong features is better than a long one padded with weak ones, and when the project needs little, say so with a few features. The rival gaps count among them: keep room for the strongest of them rather than for the weakest feature from the findings.

## What Mezkaa checks

- Every key is unique and not the id of a feature on the roadmap (`<KEY>-3`, or an old `f-` and a number); every title, `what` and `why` is not empty, and a title is under 80 characters.
- At least one evidence entry of each feature resolves: the path exists in one of its components, the finding and the ticket exist, the understanding line exists, the direction was given, the point is one of the rival research's.
- Every component is one of the project's.
- Every `depends_on` names a feature of this answer or of the roadmap, there is no cycle, and no feature is planned earlier than one it depends on.
- A title, lower-cased and without punctuation, is not the title of a Board ticket, a dropped feature, a feature on the roadmap, or another feature of this answer, and it is not the name of a feature the project already shipped.
- Every finding is used or in `unused`, and every id in `unused` is a finding.
- Every `has` and `asked` point shown is used or in `unused_points` ("the rival point P27 is neither used nor explained"), and every id in `unused_points` is a point of the rival research ("\"P99\" is not a rival point").

## The shape of the block

```json
{
  "features": [
    {
      "key": "expiring-links",
      "title": "Invitation links that expire and can be revoked",
      "kind": "security",
      "what": "An invitation link carries an expiry, and a host who removes a guest makes that guest's link stop working. The signing in internal/auth/link.go gains an expiry and a per-guest key, and the web app shows an expired link a page that says to ask the host for a new one.",
      "why": "Hosts share guest lists with names and email addresses; today a forwarded link, or the link of a removed guest, keeps that list open to anyone.",
      "evidence": [
        {"finding": "sec-1"},
        {"path": "internal/auth/link.go", "component": "api"},
        {"understanding": "u-5"},
        {"point": "P1"}
      ],
      "builds_on": ["internal/auth/link.go", "internal/invites/handler.go", "src/pages/EventPage.tsx"],
      "priority": "must",
      "size": "M",
      "impact": "high",
      "horizon": "now",
      "components": ["api", "web"],
      "depends_on": [],
      "related_tickets": []
    },
    {
      "key": "guest-reminders",
      "title": "Remind guests who have not answered",
      "kind": "feature",
      "what": "Two days before the event, guests who have not answered get one reminder email with their link. The host can switch reminders off for an event. The mailer and the stored replies already exist; the work is a template, a query and a daily job.",
      "why": "Hosts chase late guests by hand today, the chore the product exists to remove.",
      "evidence": [
        {"finding": "code-1"},
        {"understanding": "u-3"},
        {"path": "internal/invites/mailer.go", "component": "api"}
      ],
      "builds_on": ["internal/invites/mailer.go", "internal/events/store.go"],
      "priority": "should",
      "size": "S",
      "impact": "medium",
      "horizon": "next",
      "components": ["api"],
      "depends_on": ["expiring-links"],
      "related_tickets": ["STORY-7"]
    }
  ],
  "unused": [
    {"finding": "perf-1", "reason": "One query in one file: worth a ticket, too small for a roadmap feature"}
  ],
  "unused_points": [
    {"point": "P4", "reason": "The read-only limit rules out sending files to the Trash"}
  ]
}
```

Rules of this block:

- `features` is required and is a list; at most 30 features are read.
- Every feature needs `key`, `title`, `kind`, `what`, `why`, `evidence`, `priority`, `size`, `impact`, `horizon` and `components`; `evidence` and `components` are lists, and `evidence` holds objects in the forms above.
- `builds_on`, `depends_on` and `related_tickets` are lists of texts and may be left out when they are empty. `unused` is a list of objects with `finding` and `reason`, and may be left out when every finding is used. `unused_points` is a list of objects with `point` and `reason` (at most 40), and may be left out when every shown `has` and `asked` point is used.
- The values are spelled exactly: `kind` one of `feature`, `code`, `ui_ux`, `docs`, `security`, `performance`, `quality`; `priority` one of `must`, `should`, `could`; `size` one of `S`, `M`, `L`; `impact` one of `high`, `medium`, `low`; `horizon` one of `now`, `next`, `later`.
- An evidence entry in none of the six forms, or a value outside its set, makes Mezkaa reject the whole answer.

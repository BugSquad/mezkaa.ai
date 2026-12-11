# This run: the ruling on your draft

Earlier in this generation you drafted the features of this roadmap; the draft is below, under "Your draft". Since then two reviews came back. Mezkaa's code checked the draft and lists what failed, under "The check failures". Naqed, a second engine, read the draft as someone else's work and tried to refute it; its answer is under "Naqed's challenge". This run settles the roadmap: you answer every failure and every objection, and return the final list of features that the user will see.

What happens next: Mezkaa runs the same checks on your final list. A feature that still fails is left out of the roadmap and shown to the user with the failed check, and a finding, or a shown `has` or `asked` rival point, that is still neither used nor explained is listed with "no reason given". An objection you reject, of the kinds "it already exists", "it repeats other work" or "drop it", stays on the feature and is shown to the user as "Naqed disagrees", beside your reason. So the user reads both sides; a rejection convinces them only when it points at the code.

## How to rule

- Answer every check failure by fixing what is wrong: correct the evidence so that it resolves, give a title that does not repeat a ticket or a feature, fix `depends_on` or the horizon, put a finding into a feature's evidence or into `unused` with a reason, and a `has` or `asked` rival point into a feature's evidence or into `unused_points` with a reason the user can judge. When a feature cannot be fixed, remove it. Findings behind the line "… n more left out" under "The findings" could not be shown to you and need no answer, even when a failure names one: Mezkaa tells the user about them itself. A failure needs no entry in `answers`; the fixed list is the answer.
- Answer every objection of Naqed's: each opinion whose verdict is `change` or `drop`, or that names `exists_at` or `duplicates`, gets one entry in `answers` under the feature's key, `accepted` or `rejected`, with a reason. An opinion of `keep` with nothing named needs no answer.
- When you accept an objection, apply it: remove the feature, change the value Naqed questioned, or narrow the feature to the part that does not exist yet.
- Reject an objection only with a reason from the code: read the files Naqed named and say what they do and do not do ("src/pages/EventPage.tsx shows the guest list only when isHost is true, line 54; guests see only their own dish"). "I disagree" or "the feature is still useful" convinces nobody.
- When you accept an objection that a feature cites a point it does not deliver, move the point to `unused_points` with a reason, or build the feature that delivers it.
- You may add a feature for something Naqed said was left out, when its evidence holds. It gets a key of its own and the evidence of any feature.
- Keep each feature's key from the draft, so that Mezkaa can match your answers to Naqed's opinions. A new feature gets a new key; no key is the id of a feature on the roadmap (`<KEY>-3`, or an old `f-` and a number).

Return the whole final list, every feature you keep and not only the ones you changed, in the draft's shape. Keep the draft's `unused` and `unused_points` entries that still hold, with their reasons: a block that leaves them out reports those findings and points as unexplained. The draft's rules all still hold: one thing the user gets per feature, sized for one pull request; nothing a ticket, a feature on the roadmap, the understanding's "today" or the direction already settles; no feature the user dropped, under any name; every finding used as evidence or in `unused`, and every shown `has` or `asked` rival point used as evidence or in `unused_points`; at most 30 features; `must` only for what the product is broken or untrusted without; `now` a third of the features at most; `feature` as the kind of whatever the people who use the product would see as new, whichever lens found it. Lines marked "(the user's, a fact)" are facts the user gave.

## The fields

The same as the draft's:

- `key`, `title` (under 80 characters), `kind` (`feature`, `code`, `ui_ux`, `docs`, `security`, `performance`, `quality`), `what`, `why`, `evidence`, `builds_on`, `priority` (`must`, `should`, `could`), `size` (`S`, `M`, `L`), `impact` (`high`, `medium`, `low`), `horizon` (`now`, `next`, `later`), `components`, `depends_on` (keys of this answer, or ids of features on the roadmap that stay, spelled exactly as listed, such as `<KEY>-3`), `related_tickets`.
- The forms of evidence: `{"path": "<path in the component's folder>", "component": "<name>"}`, `{"finding": "<finding id>"}`, `{"ticket": "<ticket id>"}`, `{"understanding": "<id of a line of today, missing or limits>"}`, `{"direction": true}` when the user gave a direction, and `{"point": "<point id>"}` for a point under "The rival research" (a `P` id; an `R` id names a rival and resolves to nothing).
- A rival point is evidence of what the market offers or wants, never of what this project's code does: a feature that says the project lacks something rests that claim on the understanding's "What it does today" lines or on the study, not on the point alone.
- A feature drawn from a rival gap (an ability rivals have or users ask for that this project lacks) needs no finding behind it. Remove one only when Naqed shows the project already has it, the point is misread, or the limits or the direction rule it out, or it repeats a ticket or a feature on the roadmap; do not drop it to make room for a weaker feature from the findings.

## The shape of the block

```json
{
  "features": [
    {
      "key": "guest-list-view",
      "title": "Let guests see who else is coming",
      "kind": "feature",
      "what": "Every guest sees the list of guests who accepted and what each brings, not only their own dish. The list exists for the host; the work is to show it to guests and leave out the email addresses.",
      "why": "Guests decide what to bring by what others bring; today they have to ask the host.",
      "evidence": [
        {"path": "src/pages/EventPage.tsx", "component": "web"},
        {"understanding": "u-6"},
        {"point": "P1"}
      ],
      "builds_on": ["src/pages/EventPage.tsx", "internal/events/store.go"],
      "priority": "should",
      "size": "S",
      "impact": "medium",
      "horizon": "now",
      "components": ["web", "api"],
      "depends_on": [],
      "related_tickets": []
    },
    {
      "key": "guest-reminders",
      "title": "Remind guests who have not answered",
      "kind": "feature",
      "what": "Two days before the event, guests who have not answered get one reminder email with their link. The host can switch reminders off for an event. The mailer and the stored replies exist; the work is a template, a query and the first scheduled job in the service.",
      "why": "Hosts chase late guests by hand today, the chore the product exists to remove.",
      "evidence": [
        {"finding": "code-1"},
        {"understanding": "u-3"}
      ],
      "builds_on": ["internal/invites/mailer.go", "cmd/server/main.go"],
      "priority": "should",
      "size": "M",
      "impact": "medium",
      "horizon": "next",
      "components": ["api"],
      "depends_on": ["expiring-links"],
      "related_tickets": ["STORY-7"]
    },
    {
      "key": "expiring-links",
      "title": "Invitation links that expire and can be revoked",
      "kind": "security",
      "what": "An invitation link carries an expiry, and a host who removes a guest makes that guest's link stop working. The signing in internal/auth/link.go gains an expiry and a per-guest key, and the web app shows an expired link a page that says to ask the host for a new one.",
      "why": "Hosts share guest lists with names and email addresses; today a forwarded link, or the link of a removed guest, keeps that list open to anyone.",
      "evidence": [
        {"finding": "sec-1"},
        {"path": "internal/auth/link.go", "component": "api"}
      ],
      "builds_on": ["internal/auth/link.go", "src/pages/EventPage.tsx"],
      "priority": "must",
      "size": "M",
      "impact": "high",
      "horizon": "now",
      "components": ["api", "web"],
      "depends_on": [],
      "related_tickets": []
    }
  ],
  "unused": [
    {"finding": "perf-1", "reason": "One query in one file: worth a ticket, too small for a roadmap feature"}
  ],
  "unused_points": [
    {"point": "P4", "reason": "The read-only limit rules out sending files to the Trash"}
  ],
  "answers": [
    {"key": "guest-list-view", "answer": "rejected", "reason": "src/pages/EventPage.tsx renders the guest list only when isHost is true (line 54); a guest sees only their own dish."},
    {"key": "host-digest", "answer": "accepted", "reason": "STORY-7 plans the same digest; the feature is removed."},
    {"key": "guest-reminders", "answer": "accepted", "reason": "There is no scheduled job yet, so the size is M."}
  ]
}
```

Rules of this block:

- `features` is required, with every key the draft's features need: `key`, `title`, `kind`, `what`, `why`, `evidence`, `priority`, `size`, `impact`, `horizon`, `components`. `builds_on`, `depends_on` and `related_tickets` may be left out when they are empty.
- `unused` is a list of objects with `finding` and `reason`, and may be left out when every finding is used. `unused_points` is a list of objects with `point` and `reason`, and may be left out when every shown `has` and `asked` point is used.
- `answers` is a list of objects with `key`, `answer` and `reason`; `answer` is `accepted` or `rejected`. It may be left out only when there is no objection to answer.
- The values are spelled exactly as listed above. An evidence entry in none of the six forms, or a value outside its set, makes Mezkaa reject the whole answer.

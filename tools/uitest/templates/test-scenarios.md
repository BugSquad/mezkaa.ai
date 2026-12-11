# Test scenarios — <topic>

Status: draft
<!-- The line above is the status line. On approval /verify-ui changes its word "draft" to "approved" followed by the date; it never runs a draft. Start no other line with that word. -->

- Sources: <plan, spec and ledger paths, or the topic the user gave>
- Tested: branch `<branch>` at `<short commit>` (<n> uncommitted files)
- Test project: the fixed one from `tools/uitest/fixture/` (seven stories, UIT-1 to UIT-7), added as "UI Test Project"
- Mohawer messages this run will send: <n>
<!-- Each message is a real engine turn and counts against the user's usage. Count every Send, Retry included. -->

## Coverage

| Hand-check line or requirement | Scenario(s) |
|---|---|
| <the line, in the ledger's or spec's words> (<ledger file>) | S1, S3 |
| <line> | Left for you: <macOS draws it (the picker, a confirmation box…) / opens Finder or the browser / the driver cannot press keys, drag or pick from a list / needs a build run / needs credentials / needs Trello or GitHub> |

## S1 — <short name>

**What it checks:** <one or two sentences>. From: <hand-check line or requirement>.

**Starting state:**
- Screen: <which tab and screen the scenario starts on>.
- Data: <which stories sit where, which chats exist>.
- How it is set: <the fixture as it comes / steps in the app / a story file edited under the run folder's `project/`>.

**Steps:**
1. <Screen> → click "<visible text of the control>".
2. Type "<text>" into <field, named by its placeholder>.
3. …

**Acceptance criteria:**
- [ ] <something visible, e.g. "the card UIT-2 is under In progress">
- [ ] <one read of a file, e.g. "`project/.mezkaa/stories/UIT-2.md` has `status: in_progress`">

<!-- Repeat for every scenario. Include negative paths: an error, an empty list, a disabled button,
     Stop in the middle of a reply. Name controls by the text a person sees. When two controls share
     a text, say which one ("the second \"Send this question\""). -->

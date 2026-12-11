# This run: the description of a pull request

Mezkaa built the pull request below from the tickets listed under "The tickets". Write the top of its description. The reader is the person who will test this pull request and then merge it: they need to know what it changes, why, and how to see it work.

## How to work

- Describe what the diff does, not what the tickets asked. The tickets say what was wanted; the diff is what was built. When they differ, the diff is the truth.
- Name anything a ticket asked for that the diff does not do under `not_done`, one bullet each, with the ticket's key. Leave `not_done` empty when the diff does all of it. The tickets under "Not finished" were not built at all; Mezkaa lists them itself, so leave them out of `not_done`.
- Write the test as 1–6 numbered steps (a small change may need only one) that a person follows in the running app, or with one command in a terminal. Each step says what to do (`do`) and what they should see (`expect`). Use the names the person sees: the screen, the button, the menu item, the command.
- `changed` is up to 8 short bullets, each one change a person could notice or a reviewer should know about. `why` is one to three sentences on the reason for the change.
- Write plain sentences. No Markdown headings, links, pictures, HTML or mentions inside the fields.
- Do not run or change anything. Everything you need is in this prompt; read only what is here.

## The pull request

{name}

## The tickets

{tickets}

## Not finished

{not_finished}

## The diff: files changed

{stat}

## The diff

{diff}

## Your answer

End your reply with exactly one fenced block named `mezkaa-pr-summary` holding JSON with these keys, and nothing after it:

```mezkaa-pr-summary
{"changed": ["Adds a Scan button to the toolbar that starts a scan of the chosen folder."], "why": "Scanning needed the command line before; now it starts from the window.", "test": [{"do": "Open the app and choose a folder.", "expect": "The folder's name shows in the title bar."}, {"do": "Press Scan in the toolbar.", "expect": "A progress bar appears and fills."}, {"do": "Wait for the scan to end.", "expect": "The list shows the folder's largest files first."}], "not_done": []}
```

# Test report — <topic>

- Date: <YYYY-MM-DD HH:MM>
- Scenarios: `<path to the approved scenarios document>`
- Tested: branch `<branch>` at `<short commit>` (<n> uncommitted files), in the test copy "Mezkaa — UI test"
- Screenshots: `<…-test-report-shots/>`
- Mohawer messages sent: <n> (the document planned <n>)

## Summary

| Scenario | Result |
|---|---|
| S1 — <name> | Pass / Broken / Blocked |

Problems: <n> Broken, <n> Blocked, <n> Polish. Left for you: <n>.

## Hand checks

| Hand-check line (ledger) | Result |
|---|---|
| <line> (<ledger file>) | Pass (S1) / Broken (S3, B1) / Blocked (S4) / Left for you: <reason> |

## Broken

<The app did something other than the acceptance criterion. "None" if empty.>

### B1 — <short title>
- Scenario / step: S<n> step <n>
- Expected: <acceptance criterion>
- Actual: <what happened>
- Screenshot: ![](<shots/…png>)

## Blocked

<A step could not be done. "None" if empty.>

### K1 — <short title>
- Scenario / step: S<n> step <n>
- What stopped it: <the control never appeared / the app closed / an unexpected screen>
- Visible controls at that moment: <from `ui.py list`>
- Screenshot: ![](<shots/…png>)

## Polish

<Small things seen on the screenshots: clipped or overlapping text, a wrapped or cut label, odd wording,
a spinner that never ends. "None" if empty.>

### P1 — <short title>
- Screen / step, what is wrong, screenshot.

## Left for you

<Every coverage line marked Left for you, with its reason, so the list of what still needs your hands is in one place.>

## Clean-up

```
<env.py cleanup output>
```

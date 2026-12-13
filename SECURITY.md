# Security policy

Mezkaa runs AI coding engines on your machine, unattended, so we take
security reports seriously.

## Reporting a vulnerability

Please report it privately, not in a public issue or pull request:

- **Preferred:** use GitHub's private reporting form:
  **Security → Report a vulnerability** on this repository
  (https://github.com/BugSquad/mezkaa.ai/security/advisories/new).
- Or email **info@bugsquad.co** with "Security" in the subject.

Include what you found, how to reproduce it, the Mezkaa version
(Settings → General → About) and what an attacker could do with it.

We aim to acknowledge a report within 3 working days and to tell you what
we plan to do within 14 days. We will credit you in the fix's release notes
unless you ask us not to.

## Supported versions

Only the latest release gets security fixes. Mezkaa updates itself, so
installing the latest release is the fix.

## In scope

Anything that lets a run, a ticket, a web page, a pull request comment or a
Telegram message do more than Mezkaa intends, for example:

- an engine run that writes outside its worktree or reaches a network or
  tool it should not;
- a way to make Mezkaa push, merge or post to GitHub beyond what it is
  built to do;
- leaking a token, key or other secret;
- the updater installing something that is not a signed Mezkaa release.

Bugs in the engines themselves (Claude Code, Codex, Antigravity) belong to
their makers.

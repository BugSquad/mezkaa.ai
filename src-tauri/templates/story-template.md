---
# ──────────────────────────────
#  MEZKAA STORY  —  machine-readable frontmatter
#  The Conductor parses this block to route the story and drive QC.
#  Keep keys exactly as named. Remove optional keys you don't use.
# ──────────────────────────────

id: STORY-000                 # unique, stable id (never reused)
title: ""                     # short imperative title, e.g. "Build DestinationsScreen"
type: ui                      # ui | feature | bug | refactor | chore | api
component: ""                 # target sub-repo/module (declared; if omitted, Mezkaa infers it)
platform: ""                  # android | ios | mobile | web | desktop | backend
priority: P2                  # P0 (now) | P1 | P2 | P3
status: ready                 # backlog | ready (authored) → in_progress → in_review → done | blocked
estimate: M                   # S | M | L   (optional)
depends_on: []                # list of story ids that must finish first, e.g. [STORY-002]
labels: []                    # free-form tags, e.g. [destinations, pagination]

# Design linkage (Figma)
design:
  # links:                    # design links (https://), added in Mezkaa's ticket editor
  #   - url: "https://www.figma.com/design/…"
  #     label: "Main list"
  figma_file: ""              # Figma file URL
  frames:                     # one entry per screen/state to implement
    - name: ""                # human name, referenced from the body, e.g. "Destinations / List"
      node: ""                # Figma node URL (…?node-id=…)
      state: default          # default | empty | error | loading
  theme_ref: ""               # optional path to design tokens/theme, e.g. "UI/lumen_theme.json"

# Visual QC / automation
qc:
  route: ""                   # deep link to the screen if one exists, e.g. "app://destinations"
  nav_flow: ""                # path to the Maestro/Playwright flow; the implementing agent
                              #   authors this on completion, e.g. "qc/flows/destinations.yaml"
  test_env: seeded            # seeded | mock | live   (how the app is fed data for QC)
  states_to_capture: [default]  # which frame states QC must screenshot & compare to Figma

# Supporting docs the engine MUST read before implementing
references:
  api: []                     # endpoint docs, e.g. ["docs/mds/end-points/destinations"]
  db:  []                     # schema files, e.g. ["docs/database/lumen.sql"]
  assets: []                  # required assets, e.g. ["img_placeholder_destination.png"]
  conventions: []             # shared rules, e.g. ["Dashboard_UI_Instructions.md#general-instructions"]

# What "done" must produce besides source code
deliverables: [source, nav_flow, tests]
---

## User Story
<!-- As a <persona>, I want <capability> so that <benefit>. -->

## Context
<!-- Where this fits, the current state of the module, related screens/stories. -->

## Requirements
<!-- Numbered, narrative. Be specific; this is what the engine implements. -->
1.
2.
3.
<!-- Always state required screen states explicitly: Loading / Success / Empty / Error. -->

## UI / Design Notes
<!-- Details NOT obvious from Figma: spacing, rounded corners, shadows, responsive rules,
     placeholder behavior. Reference frames by their `design.frames[].name`. -->

## Data / API Contract
<!-- Endpoints, request/response shape, pagination, error mapping. Link `references.api`. -->

## Acceptance Criteria
<!-- Testable. Use Given/When/Then. These drive QC pass/fail. -->
- [ ] Given <context>, When <action>, Then <outcome>.
- [ ] Screen matches Figma frame "<frame name>" (AI visual review).
- [ ] All declared states handled.

## Out of Scope
<!-- Explicitly excluded items, to prevent scope creep. -->

## Technical Notes / Constraints
<!-- File/package placement, patterns to follow, utilities to reuse, conventions to obey. -->

## Definition of Done
- [ ] Implemented and reviewed by a *different* engine than the author.
- [ ] `nav_flow` authored and committed; visual QC passes vs Figma.
- [ ] All acceptance criteria checked.

HOW MEZKAA RUNS TICKETS
This is Mezkaa as built; check the project's files and history for specifics. A table or plan you write in this chat does not reach a run: only the ticket files do (their text, depends_on and feature).

<!-- code: lib.rs play_run, closure_walk, provisional_names, unfinished_dependencies -->
Starting a run
- ▶ Run in the status strip starts every ready ticket. ☰ (Guided Play) starts only the tickets the user ticks, plus the ready tickets they depend on. A card's ▶ Run runs just that ticket, apart from any run.
- ▶ skips a ticket that waits on one that cannot run (in Backlog, parked, or running on its own from its card) and says why; ☰ refuses to start instead.
- Each ticket gets a provisional feature first: its feature line, else a label, else its own key. The plan may regroup it.
- Start refuses when a ticket depends on one that is neither in this run nor finished: "merge its PR first".

<!-- code: orchestrator.rs dep_satisfied, blocked_by; lib.rs FINISHED_STATUSES -->
Dependencies
- depends_on lists a ticket's written dependencies. A dependency in the run counts as satisfied once it reaches in review: its work passed review and was merged into its own feature branch. It does not wait for a PR, or for main.
- A dependency outside the run counts only when its status is done or merged.
- When a dependency parks or fails, the tickets waiting on it park too ("blocked by TIDE-12: …"), so their feature can still be delivered. While a re-plan is pending, a dependency the plan only inferred holds its dependents back instead of parking them.

<!-- code: run_plan.rs build_plan_prompt, validate; lib.rs drop_cycle_deps, regroup_features, new_feature_cycle; features.rs undeliverable, dependency_cycle; orchestrator.rs apply_run_plan, plan -->
The Start plan
Before the first ticket runs, the Orchestrator plans the run. Its plan can:
- order the tickets, most urgent first;
- add inferred dependencies that depends_on misses;
- split a large ticket into phases;
- mark a ticket "alone": nothing else runs while it does;
- name conflict pairs: tickets that touch the same code and never run at the same time;
- regroup fresh tickets into features (never one whose feature already has a branch or a PR);
- lower max_parallel.
So a ticket can wait for more than its depends_on: its place in the order, an inferred dependency, a conflict with a running ticket, or an "alone" mark.
A plan that breaks a rule is dropped whole, and the run goes on by Mezkaa's own order (priority, then board order); only a bad feature entry, or a split of a feedback ticket, is dropped on its own. Over a feature dependency cycle only the Orchestrator's additions give way: an inferred dependency that would close one is dropped (the two tickets run apart instead, a conflict pair), and such a regroup is undone. A cycle in the written depends_on stays: those features are never delivered (a pr_failed line, "feature dependency cycle"). The plan's lines, and what it dropped, are in the run's timeline (kinds plan and plan_rejected).
The Orchestrator plans again after a park, an answer, or an engine pausing or coming back. A re-plan only reorders and re-marks ready tickets; it never changes features or splits.

<!-- code: limits.rs Limits; config.rs default_max_parallel, Orchestration::engine_parallel; orchestrator.rs caps_from, plan, story_limit_reason; lib.rs plan_parallel, start_orchestration (cfg of paths[0]) -->
Limits
- max_parallel is "Stories at once" in Settings → Limits (default 2). It counts per engine: each engine has at most that many runs going at once, and writing, fixing, reviewing and Orchestrator calls each take a slot. The plan can lower it, never raise it. A component's own config.toml max_parallel is ignored, but a per-engine engine_parallel override in the first component's [orchestration] still applies: it sets that engine's slots in place of Stories at once, and the plan can lower it too.
- run time (default 120 minutes): past it Mezkaa starts nothing new, lets the running work finish, and stops.
- time per ticket (default 120 minutes of engine time): past it the ticket parks.
- fix rounds per ticket (default 6) after a failed review.

<!-- code: features.rs feature_slug, feature_branch, stacked_on, feature_worktree; orchestrator.rs prepare_feature, merge_stacked, stacking_note; git.rs ensure_feature_branch, origin_default_branch; delivery.rs preflight base_refs -->
Features and branches
- One feature is one branch, feature/<slug>, and one PR per component it touches.
- Each ticket works on its own branch, agent/<key>, in a worktree under .mezkaa/wt/, cut from its feature branch. When its review passes, Mezkaa merges it into the feature branch.
- A new feature branch starts from the repository's default branch on GitHub (usually main) as fetched at Start, or from the feature it builds on when that branch exists. Once a feature branch exists, Mezkaa never brings the default branch (main) into it.
- Stacking: a feature whose tickets depend on tickets of another feature is stacked on that feature. Before each run of its tickets, Mezkaa merges the newer work of the features it is stacked on into its branch. When that merge conflicts, Mezkaa merges the dependency's branch into the ticket's own worktree instead, and the ticket's own run resolves the conflict before doing its work.

<!-- code: orchestrator.rs finalize (BlockerKind::MergeConflict), merge_for_repair, may_consult; config.rs OrchestratorSettings -->
Merge repair
When a ticket passed review but its branch conflicts with its feature branch, the Orchestrator can order a repair round: Mezkaa merges the feature branch into the ticket's branch, the ticket's run resolves the conflicts, and Mezkaa commits the merge. By default a ticket gets 1 repair round per problem and 3 per ticket; after that it parks.

<!-- code: features.rs ready_for_delivery, undeliverable, feature_report (Errored into parked), failed_dependency; lib.rs deliver_ready (delivered set even on failure); delivery.rs deliver_feature (incomplete = draft), choose_base -->
Delivery and PRs
- A feature's PR opens once every ticket in it is settled (in review, parked or failed) and at least one is in review. The PR is a draft while any of its tickets is parked or failed. Its in-review tickets then move to Testing.
- A stacked feature waits until the features it builds on are delivered. Its PR's base is the first of those feature branches once GitHub has it, otherwise the default branch (usually main). The base is chosen when the PR opens; Mezkaa does not change it later.
- Mezkaa never merges a PR, and it never merges anything into the default branch (main). Merging is the user's, on GitHub.
- Merging a PR into the default branch (usually main) changes only that branch. When two feature branches both edit a file, merging one of them into main does not remove their conflict: the other branch still holds its own edit, and Mezkaa does not bring main into it.
- A ticket in review without a PR: its work passed review and sits on its feature branch, but the feature is not delivered yet. Usually another ticket of the feature is still running, or the feature waits for one it is stacked on. Or the run stopped before the feature was settled. Or its delivery failed: each feature is tried once per run (again only after an answer puts one of its tickets back in), and a feature stacked on one that failed or had nothing to deliver is held back, never delivered against the default branch. A pr_failed or pr_skipped line in the timeline says why.

<!-- code: orchestrator.rs plan (Action::Park), park_story, park_offer; timeline.rs notify_parked -->
Parking
A ticket parks (Needs you) when it needs a person: checks or review still failing after its fix and repair rounds, a decision still open after the Judge's tries, its time limit, the Orchestrator being unavailable, or a dependency that parked. Its notice says why, lists what Mezkaa tried, and offers answers. A park leaves the rest of the run going.

---
name: implement-spec-run
description: Implement a whole /to-spec spec and its /to-tickets tickets on one integration branch through supervised workers on Orca or Herdr, ending in a single PR. Use only when the human asks to implement a spec or tranche with workers. For an ad-hoc set of tickets, which land in the fewest PRs the grouping rules allow, use orchestrate-tickets.
---

Implement a spec, a parent issue with sub-issue tickets, as one unit. Workers build tickets in
parallel where the blocked-by edges allow, their work lands on one integration branch, and one PR
carries the whole spec. This is `mattpocock-skills:implement-spec` with supervised workers in place
of subagents, on Orca or on Herdr. Read `docs/agents/orchestration.md` first: it holds the tier
table, the Postgres lane, launch, question and cleanup rules, the worker briefs and the integration
branch rules this skill applies.

## 1. Pick and load the backend

Pick the backend and load it as *Picking the backend* in `docs/agents/orchestration.md` says. On
Orca, also run `<orca> skills get orchestration --reference references/placement-and-remote.md`
before creating a worktree. This step is done when the guides have printed (Orca) or the
`herdr-orchestrate` check passed (Herdr), and the backend is fixed for the run.

## 2. Build the task graph

Read the spec and its sub-issues with the commands in `docs/agents/issue-tracker.md`. Each ticket
names its spec under `## Parent`, and blocked-by edges are GitHub's native issue dependencies. Read
`GLOSSARY.md` and the ADRs the spec cites, so the briefs use the glossary's terms.

For every ticket, record its blocked-by edges, its database flag and its model tier and effort.
Chain database-touching tickets as *Postgres lanes* says. Resolve each premise a ticket cites
against the tree, not against the spec's own references: the repo changes between the spec and the
run. This step is done when every ticket has edges, a database flag and a tier, and the frontier
(tickets with no open blockers) is known.

## 3. Show the plan

Print one table: ticket, edges, database flag, tier, effort, and the integration branch name
(`feat/<spec-slug>`). Wait for the human's approval before creating anything.

## 4. Create the integration branch

Run `git fetch origin`, create `feat/<spec-slug>` from `origin/main` and push it. A branch with no
open PR runs no CI. Start a merger worker in one integration worktree for the run, on `sonnet`. Keep
that worktree for the run and reuse it for every later merge and for the final fixes.

**Orca.** Start the merger on a new top-level worktree based on `origin/feat/<spec-slug>`, with
`--agent claude --model sonnet`. Reuse it by its exact `id:` selector.

**Herdr.** Create the worktree with `git worktree add <dir> feat/<spec-slug>` in the directory
`herdr-orchestrate` *Launch* step 1 names. Start the merger in it as *Launch* step 2 says, with the
`hc` name `spec-<spec>-merge`, `--model sonnet` and no slash command, so its briefing is the launch
prompt. The briefing says that it is the run's merger, that it fast-forwards and pushes
`feat/<spec-slug>` only when the coordinator's terminal (`$HC_TERMINAL_ID`) asks, and that it
changes no file unless it is sent a fix. Record its address.

This step is done when the merger worktree has the integration branch checked out and its selector
(Orca) or terminal address (Herdr) is recorded.

## 5. Dispatch the frontier

Write each worker's brief by filling in [`brief.md`](brief.md), keeping the sections marked for the
backend in use. On Orca the brief is the task spec and carries Orca's task-spec contract (target,
change, constraints, ownership, observable acceptance).

**Orca.** Create the Run, then one Task per ready ticket. Start each worker with `--worktree
new-top-level --base-branch origin/feat/<spec-slug> --agent claude --model <tier>`, plus `--effort`
where the tier table sets one. Type `/mattpocock-skills:implement #N` into each worker as
*Launching `/mattpocock-skills:implement`* says. This step is done when every frontier worker has a
start receipt whose `launch.effective` matches its requested tier and whose `terminal send` receipt
shows the turn started.

**Herdr.** Run `git fetch origin`, then follow *Launch* in the `herdr-orchestrate` skill for each
ready ticket, with these values: the branch is `feat/<spec-slug>-t<N>`, `<base>` is
`origin/feat/<spec-slug>`, the briefing is the filled-in `brief.md`, and the launch prompt is
`/mattpocock-skills:implement #N`. This step is done when every frontier worker's agent reports
`working` after the `/mattpocock-skills:implement` prompt, and no worker sits at a trust prompt the
human has not answered.

## 6. Coordinate and merge

**Orca.** Follow Orca's wait loop. A worker is settled when it sends `worker_done`.

**Herdr.** Follow *Coordinate* in the `herdr-orchestrate` skill. A worker is settled when its agent
is `idle` or `done` and its final message carries the four report fields from *Postgres lanes*. One
that settles without them is still working or stalled: read it and prompt it, as that section says.

On either backend, answer an `ask` as *Questions from workers* allows and send everything else to
the human. When a worker settles:

1. Verify it as *Verifying a worker* says. Missing evidence goes back to the worker as a follow-up
   message.
2. Have the merger worker fast-forward the integration branch to the worker's branch and push it. On
   Herdr, ask it with `hc send <merger> "<instruction>"`, in plain text, and wait for it to settle. A
   branch that no longer fast-forwards goes back to its worker: merge the integration tip, rerun the
   ticket's tests, report again.
3. Release the worker as *Cleanup and follow-ups* says for the backend. Any ticket whose blockers
   have now all merged joins the frontier: dispatch it as Step 5 does, from the new tip.

This step is done when every ticket is merged into the integration branch or has a named blocker
recorded on its issue.

## 7. Review the whole

On the integration branch, in the merger worktree, run every lane the aggregate diff touches, with
one agent on the database at a time. Run `/mattpocock-skills:code-review` against `origin/main`. If
the aggregate diff touches a sensitive row in the tier table, run the review on an `opus` worker.
Send every finding to one fix worker on the integration worktree and rerun the lanes it touched. On
Herdr, start the fix worker only while the merger is `idle`, as Step 5 does with these values
instead: the `hc` name `spec-<spec>-fix`, the integration worktree as `--cwd` with no new worktree,
and no slash command, so its filled-in brief is the launch prompt. This step is done when the lanes
are green and the review has no open in-scope findings.

## 8. Open the PR

Push the integration branch, then open one PR to `main`. Write the body with the
`mattpocock-skills:pr` skill, from the aggregate diff and the tickets' closing comments. End it with
a Closing keyword section holding `Closes #<spec>` and one `Closes #N` line per merged ticket. The
repo is public, so apply *Public text* to the body. The human merges.

## 9. Report

Report: the PR link, per ticket its outcome, tier used, database time against total time and a link
to its closing comment, the review result, and the follow-up issues filed as *Cleanup and follow-ups*
says. The worktrees stay until the human merges the PR.

**Orca.** Release each terminal and mark the worktrees `in-review`. `worker-list --run <run_id>
--terminal-state reclaimable` returns none.

**Herdr.** Release nothing. `hc ls --table` shows none of the run's terminals `working` or
`blocked`. List each worker's terminal address, name, space and worktree path, the merger's
included, so the human can find them, as *Release* in the `herdr-orchestrate` skill says.

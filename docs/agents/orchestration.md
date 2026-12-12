# Orchestration policy

Tier, database, timing, question and cleanup rules for the coordinator that fans tickets out to
workers. Two skills hold the procedure: `implement-spec-run` for a whole spec landing as one PR, and
`orchestrate-tickets` for an ad-hoc set of tickets that land in the fewest PRs the grouping rules
below allow. The rules apply to both unless a section says otherwise.

Both skills run on Orca or on Herdr, whichever the human names. On Herdr the coordinator keeps the
ticket graph itself and starts each ticket once its blockers have landed, since Herdr has no task
DAG. Each section gives the Orca form and the Herdr form where they differ.

## Picking the backend

Use the backend the human names. When they name none, use Herdr if `HC_TERMINAL_ID` is set (the
Herdr app) and Orca if the session was started in an Orca terminal. When both or neither apply, ask.
Use one backend for the whole run.

**Orca.** Resolve the Orca executable as the `orchestration` skill's stub directs. Run `<orca> skills
get orchestration` for the run, wait loop, `worker_done` handling and release. Run `<orca> skills get
orchestration --reference references/coordinator-loop.md` before building a DAG.

**Herdr.** Load the `herdr-orchestrate` skill (user scope, `~/.claude/skills/herdr-orchestrate`),
which drives the Herdr app through `hc`. Confirm `HC_TERMINAL_ID` is set and `hc ls` answers. The
Herdr window may be on another machine, so do not require `herdr-app status`. Do not test
`HERDR_ENV`: the app does not set it. If the check fails, stop: these commands do not work outside
the Herdr app.

## Public text

The repo is public, and so is every issue, comment, commit and PR body. The consuming applications
are private. Never put their code, their ADR or issue text, or links to them in anything a worker or
the coordinator writes. Describe a need in gnomon's own terms from `GLOSSARY.md`, and call them "the
consuming applications".

Check a claim against the code before posting it to an issue or a PR.

## Before a ticket starts

The coordinator settles these before it launches the ticket's worker:

- Every locking and concurrency decision the ticket depends on is recorded in an ADR.
- A schema change and a strict speed target are in separate tickets where that is possible.
- A design question that a spec leaves open has the human's answer. One such question is how an
  API-only replica learns that a worker runs elsewhere (#49).
- The plan table says whether the ticket changes a measured path, one that a case of the performance
  suite times.

## Grouping tickets into PRs

A PR is the unit the human reviews and merges, so the coordinator opens the smallest number that
keeps each one reviewable. It groups two or more tickets into one PR when all of these hold:

- They edit the same file or the same component, or one is blocked by the other. Two PRs touching
  the same lines force a stack or a rebase, which costs the human more than one larger diff.
- None of them touches a sensitive row in the tier table below, and none adds or changes a migration
  file. Those stay in their own PR, so a reviewer can accept or revert one alone.
- The combined diff stays small enough for one review. As a rule of thumb, stay under about 400
  changed lines and 10 files, and split a group that passes either.
- No ticket in the group is a decision ticket waiting on the human.

Two tickets that change the same generated output (the OpenAPI document, the stubs and types) make
their PRs conflict in those files even when no hand-edited file overlaps. The plan table flags the
second PR as certain to conflict. Its worker resolves it by merging `origin/main` and rerunning the
generator, never by hand-merging the generated files.

Everything else gets its own PR. Unrelated tickets that merely share an area stay separate. When in
doubt, ask the human in the plan table rather than guess.

A group is one branch and one PR, built the way a spec run builds its integration branch:

- The group branch comes off `origin/main`, named `feat/<slug>` or `fix/<slug>` for the group.
- Its tickets run one after another, each in its own worker session, and each worker starts from the
  branch tip left by the one before. On Orca, start each later worker with `--base-branch <previous worker's local branch>`. Each worker names its
  branch `<group-branch>-t<N>` and does not push. The last worker renames its branch to the group
  name before it pushes, so one branch carries every commit in order. Orca names a new worktree's
  branch itself, so every worker renames it first.
- Each worker runs the standalone brief below, commits with `Closes #N` for its own ticket, and does
  not push or open a PR. Only the last worker pushes, opens the PR with a `Closes #N` line for every
  ticket, and runs `/mattpocock-skills:code-review` against `origin/main` over the whole diff.
- Each worker still comments on its own issue, and the coordinator verifies each ticket. The group's
  PR link goes in every ticket's report line.

## Worker settings profile

A worker uses few of the plugins, skills and claude.ai connectors that an interactive session loads.
A machine may keep a trimmed profile for workers in `~/.claude/worker-settings.json`.

On Herdr, when that file exists on the machine the worker runs on, add
`--settings ~/.claude/worker-settings.json` to the `claude` argv of every `hc run` that starts a
worker, review and fix workers included. When it does not exist, leave the flag out, because
`claude` exits on a missing settings file.

Orca's `worker-start --agent claude` takes no extra Claude arguments, so workers started that way load
the full set. Do not add the flag to Orca's default Claude arguments, which also apply to the human's
own sessions.

## Model tier per worker

The coordinator passes `--agent claude --model <tier>` on every Orca `worker-start`, and `--model <tier>` in the `claude` argv of every Herdr `hc run`. This table is the human naming the model, which
Orca's guide requires before the coordinator passes `--model`. The coordinator may raise a tier for
one ticket. The table is the floor.

| Work | Model | Effort |
|---|---|---|
| `/mattpocock-skills:implement` on a ticket that touches none of the sensitive rows | `sonnet` | default |
| A ticket touching Tenant isolation or RLS, JWT verification or token issuers (ADR-0018), Erasure or Vacuum (ADR-0003), invoker-mode Store functions (ADR-0009), or migration files (ADR-0006) | `opus` | `high` |
| `/mattpocock-skills:code-review` worker on a diff that touches a sensitive row but was implemented below `opus` | `opus` | `high` |
| Read-only checks: issue status, CI watching, `gh` queries | `haiku` | default |

## Launching `/mattpocock-skills:implement`

A worker cannot invoke `/mattpocock-skills:implement`: it is user-invocation only
(`disable-model-invocation`), so a spec line saying "invoke the skill" cannot run. The coordinator
types it instead.

1. The worker's first prompt (on Herdr, `--append-system-prompt`) is a briefing spec, not the procedure. It carries the branch name, the
   database flag, ownership, the report format, and this instruction: "Read the issue, then end your
   turn with no further tool calls. `/mattpocock-skills:implement #N` will be typed into this
   terminal. Do not substitute `/mattpocock-skills:tdd` plus `/mattpocock-skills:code-review`."
2. Read `mode` in the Orca start receipt first. `terminal` means `orca terminal send` reaches the
   worker. `structured` is a chat worker, and `terminal send` refuses it: stop the worker and ask the
   human to set new agent tabs to CLI in Orca. Do not type into a chat worker through
   `orchestration send`.
3. The receipt reads `ready` before the briefing turn ends. Wait for that turn to end, then run
   `orca terminal send --terminal <handle> --text "/mattpocock-skills:implement #N" --enter
   --wait-submit 30`. The receipt separates input accepted from turn started. A timeout means the
   command is queued. Check the worker before resending, and reissue only with the reported
   `--retry-request` ID.
4. The briefing turn's end raises a "worker stopped without reporting" escalation on Orca. Ignore
   that one.

On Orca, start workers without `--terminal`: `--model` and `--effort` cannot combine with it, and
every `worker-start` passes a model tier.

On Herdr there is no step 2 and no `hc send`: Claude Code refuses a user-only skill that arrives as a relayed message. The coordinator passes the briefing with `--append-system-prompt` and `/mattpocock-skills:implement #N` as the last element of the `claude` argv, which Claude Code runs as typed input, and it leaves the "end your turn" sentence out of the briefing. A new worktree path may first show a trust prompt, which only the human answers. The `herdr-orchestrate` skill has the sequence.

## Postgres lanes

A ticket is database-touching when a lane needs a running Postgres: Store and Pipeline integration
tests, RLS tests, the Supabase CLI apply test, and the PgBouncer and Supavisor conformance runs.
Tickets with no database need (docs, pure unit tests, type and stub generation) run in parallel with
anything, except during a timed set (*Timing runs*).

Run at most two database-touching tickets at once. This is a trial: if a failure traces to the two
sharing the machine, go back to one at a time and tell the human.

- Each worker sets its own `GNOMON_TEST_CONTAINER_PREFIX`, so the two never share a Postgres server.
- Two tickets that edit the same migration file run one after the other.
- Lanes 3 and 4 use fixed port blocks, so one worker at a time runs either of them.
- A fresh worktree needs `lake build --wfail` in `lean/` before any lane that runs `erase_oracle`,
  including `scripts/test.sh` and `scripts/coverage-map.sh`.

Chain a waiting ticket with `--deps` on Orca. On Herdr, start it only after the worker it waits for
settles.

A worker owns the lifecycle of any database it starts. It uses the repo's documented command to
start one, stops it when the lane ends, and confirms it is down before it reports done. If the repo
has no documented command yet, the worker asks and does not invent one.

Each worker's report has four fields: its branch (and the PR link, where it opens one), its
wall-clock time inside database lanes, its total wall-clock time, and "database stopped: yes". A
report missing a field goes back to the worker.

## Timing runs

A timed set is a run of the performance suite, or of other timings, that a ticket's result rests on.
Only a ticket that changes a measured path runs the full set.

- Before a timed set starts, the coordinator asks the human to pause other heavy work on the host. No
  other worker runs database work or a heavy build until the set ends.
- No timed set runs during the host's weekly disk trim, which starts early on Monday and has taken up
  to 8 hours.
- A run flagged only for disk I/O pressure counts.
- A missed budget, a Search or Resolution p95 up by 20% or more, or a pair with a run flagged for
  load gets one paired rerun without asking: the run before the change and the run after it, back to
  back on the same seeded content. If the same result comes back, ask the human.
- A ticket's stop condition on a timing result applies after that rerun.

## Worker briefs

Both briefs go into every worker's spec, copied in whole, since the worker has no other copy. A
worker on a ticket that changes a measured path also gets *Timing runs* copied in. Steps 1 to 3 and
6 to 8 are common. A spec run (`implement-spec-run`) and a standalone run
(`orchestrate-tickets`) differ in steps 4 and 5.

> 1. Read `GLOSSARY.md` and the ADRs the ticket cites, and use the glossary's terms in code, tests
>    and comments. If your work contradicts an ADR, stop and say so in your report, citing the ADR
>    number. Where the spec leaves a value open (an attempt limit, a timeout, a page size, a name),
>    pick one and record it with the code that uses it.
> 2. Run `/mattpocock-skills:implement #N` when it arrives: typed into your terminal on Orca, or as
>    your first prompt on Herdr. It drives
>    `/mattpocock-skills:tdd` at the seams the ticket names. When the tests are green, apply the
>    ticket's named mutation to the finished code, keep the failing run, and revert the mutation.
> 3. Run every lane the diff touches, and quote the passing output. Start the database only for a
>    lane that needs it, and stop it when the lane ends.
> 4. Run `/mattpocock-skills:code-review` against `<review-base>`.
> 5. `<finish>`
> 6. Comment on your issue: the design chosen, the test that proves it, the named mutation's failing
>    run, the mutation job's survivors for your branch, the `/mattpocock-skills:code-review` result,
>    and your branch (and PR, where you open one). Take the survivors from the `mutants` job's summary
>    on your PR, or, where you open none, from the same run on your machine
>    (`docs/testing/mutation.md`, *The lines a change touches*). List there too every out-of-scope
>    finding and every value you picked, and put the picked values in the PR body where you open the
>    PR.
> 7. If you are blocked, comment the blocker on the issue before you report.
> 8. Report done with the four fields in *Postgres lanes*: on Orca in your `worker_done` summary, on
>    Herdr in your final message.
>
> Everything you write to the issue, a commit or a code comment is public. Never name the consuming
> applications or quote their text.

**Spec run.** `<review-base>` is the integration branch. `<finish>` is: "Commit with no `Closes #N`,
since the one PR closes every ticket. Merge the integration tip into your branch and rerun the tests
that touch the merge. Do not push. Do not open a PR."

**Standalone run.** `<review-base>` is `origin/main`. `<finish>` is: "Commit with `Closes #N` in the
message. Push the branch and open a PR whose body carries `Closes #N`, written with
`/mattpocock-skills:pr`. Merging is the human's call." A worker that is not last on a group branch
instead commits and stops, as *Grouping tickets into PRs* says.

## Verifying a worker

Before merging or releasing a worker, confirm with `gh` and `git`:

- The issue has a closing comment showing the `/mattpocock-skills:code-review` result, the mutation
  job's survivors for the branch (or that there are none), and the named mutation's failing run,
  shown after the test went green. Transcripts never show
  `/mattpocock-skills:tdd` or `/mattpocock-skills:code-review` as skill calls, so this comment is the
  evidence that `/mattpocock-skills:implement` ran.
- Out-of-scope findings and picked values appear in that comment. The PR body lists the picked
  values, so the human can change one at review.
- The report has all four fields.
- No database is left running.
- `git diff --stat <base>...<branch>` touches no sensitive row in the tier table, or the worker ran
  on `opus`. Otherwise start the tier table's review worker on the branch first. `<base>` is the
  integration branch in a spec run and `origin/main` in a standalone run.
- Spec run: the worker's branch contains the integration tip, and no commit message or comment
  closes the issue.
- Standalone run: the branch is pushed and its PR body carries `Closes #N`. For a group, only the
  last worker's check applies to the branch and PR, and the body must carry a `Closes #N` line for
  every ticket in the group. Earlier workers need only a commit on the group branch.

Missing evidence goes back to the worker as a follow-up message, so files change only through
workers.

## Questions from workers

The coordinator answers a worker's `ask` (on Herdr, a worker in the `blocked` state, or an `idle` one
whose last message is a question) only from the
ticket, `GLOSSARY.md`, an ADR or this file, and quotes the source. It applies the rerun rules in
*Timing runs* without asking. A question that conflicts with an ADR, changes scope, or blocks the
worker with no answer in those sources goes to the human. The worker records the blocker in the
issue.

Whenever a question waits on the human, the coordinator also sends a push notification with the
`PushNotification` tool, which reaches the human's phone when Remote Control is connected.

When a ticket has run for 12 hours, waits included, the coordinator asks the human whether to
continue, cut scope or park it.

## Integration branch (spec runs)

`implement-spec-run` lands every ticket on one branch, `feat/<spec-slug>`, and opens one PR from it
once the whole is green. Three rules keep that branch sound.

- Workers branch off the integration tip and never push or open a PR. A single merger worker, kept
  in one worktree for the run, fast-forwards the integration branch to each verified worker branch
  and pushes it. On Herdr the merger is a Herdr worker in that worktree, asked for each merge with
  `hc send`. A branch with no open PR runs no CI.
- A ticket starts only after its blockers have merged, not when they report done, so its worktree
  contains their code. A dependent ticket that waits for a merge still waits for the *Postgres lanes*
  limits too.
- The PR opens after the final lanes and review pass on the integration branch, never as a draft
  after the first merge. Opening it earlier starts CI runs on a branch that has not been verified
  locally.

## Cleanup and follow-ups

The closing comment is the record of out-of-scope findings, and the repo has no `has-followups`
label. After the PR opens, the coordinator files a finding as its own issue, with the `needs-triage`
label, only when it:

1. breaks correctness, Tenant or Scope isolation, or Erasure,
2. misses a performance budget,
3. needs a SQL change before the first tagged release (ADR-0006),
4. blocks a spec ticket, or
5. makes a test or CI fail for a reason unrelated to the change under test.

The issue says which of these it meets, and the report links it. Every other finding stays in the
closing comment, and the report says so.

At each merge, the coordinator asks the human to triage the new issues, including whether each joins
the *Code complete* milestone, whose description defines code complete.

Before `worker-stop` or removing a worktree, run `git status` in it. A worker that looks idle may
hold uncommitted edits, and a stop leaves them on disk with no session to finish them.

On Orca, the coordinator releases a settled worker's terminal and marks its worktree `in-review`.
Herdr has no release, so the coordinator leaves the agent and space alone and reports the space ID and terminal address. On both, the worktree stays until the human merges the PR and removes it.

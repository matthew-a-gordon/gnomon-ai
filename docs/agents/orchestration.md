# Orchestration policy

The rules gnomon adds to spec-factory's shared process (`/spec-factory:implement-spec-run`,
`orchestrate-tickets` and `backlog-sweep`). The checks, the sensitive areas, the models, the stacks
and the required comment lines are in `.claude/factory.toml`. A worker has only its brief, so the
coordinator copies into it each rule below that applies to the ticket.

## Public text

The repo is public, and so is every issue, comment, commit and PR body. The consuming applications
are private. Never put their code, their ADR or issue text, or links to them in anything a worker or
the coordinator writes. Describe a need in gnomon's own terms from `GLOSSARY.md`, and call them "the
consuming applications".

Check a claim against the code before posting it to an issue or a PR.

## Approval

Approving a spec and its test seams covers its tickets. A change to the architecture or the schema
still needs its own approval. A backlog ticket needs no design approval, and one that turns out to
need a decision stops and asks.

A worker follows its brief, which leaves code review to a second session, started when the checks
ask for one.

## Tools

`mise.toml` pins the tools (see Development in the README). A worker runs `mise run setup` once in
its worktree, and runs each command through `mise exec --` or as a task from `mise tasks`, because
its shell may not have mise active.

## Before a ticket starts

The coordinator settles these before it launches the ticket's worker:

- Every locking and concurrency decision the ticket depends on is recorded in an ADR.
- A schema change and a strict speed target are in separate tickets where that is possible.
- A design question that a spec leaves open has the human's answer.
- The plan table says whether the ticket changes a measured path, one that a case of the performance
  suite times.

## Database lanes

A ticket is database-touching when a check it needs starts Postgres, which includes every ticket
whose diff makes the gate run the suite.

- Run at most two database-touching tickets at once. This is a trial: if a failure traces to the two
  sharing the machine, go back to one at a time and tell the human.
- Two tickets that edit the same migration file run one after the other.
- A worker that runs the suite itself sets its own `GNOMON_TEST_CONTAINER_PREFIX`, as the gate does.
- Lanes 3 and 4 are the `lane3` and `lane4` stacks. Run them with `GNOMON_TEST_CONTAINER_PREFIX`
  unset, so the stack check sees their containers.
- A worker stops any database it starts and confirms it is down before it reports.

## Generated files

Two tickets that change the same generated output (the OpenAPI document, the stubs and types) make
their PRs conflict in those files even when no hand-edited file overlaps. The plan table flags the
second PR as certain to conflict. Its worker resolves it by merging `origin/main` and rerunning the
generator, never by hand-merging the generated files.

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

A worker on a ticket that changes a measured path gets this section in its brief.

## The issue comment

- Apply the ticket's named mutation, and report its failing run.
- Add a line starting `Mutant-survivors:` that lists what the mutation run left alive in the lines
  the branch changed, or says `none`. Take it from the `mutants` job's summary on the PR or, with no
  PR, from the same run on your machine (`docs/testing/mutation.md`, *The lines a change touches*,
  with the review base in place of `origin/main`).
- Where a spec leaves a value open (an attempt limit, a timeout, a page size, a name), pick one,
  record it with the code that uses it, and list it in the comment and in the PR body.

## Follow-ups

The closing comment is the record of out-of-scope findings. Beyond the `has-followups` label, the
coordinator files a finding as its own issue, with the `needs-triage` label, only when it:

1. breaks correctness, Tenant or Scope isolation, or Erasure,
2. misses a performance budget,
3. needs a SQL change before the first tagged release (ADR-0006),
4. blocks a spec ticket, or
5. makes a test or CI fail for a reason unrelated to the change under test.

The issue says which of these it meets, and the report links it. Every other finding stays in the
closing comment, and the report says so.

At each merge, the coordinator asks the human to triage the new issues, including whether each joins
the *Code complete* milestone, whose description defines code complete.

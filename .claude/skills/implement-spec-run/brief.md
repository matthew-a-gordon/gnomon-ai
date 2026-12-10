<!-- Worker brief. Copy this file, replace every <placeholder>, drop the sections marked for a case
or backend that does not apply, and delete the comments. Write the copy with the Write tool: a shell
heredoc runs the backticks in it. On Orca the copy is the task spec. On Herdr it goes in
`--append-system-prompt`, and `/mattpocock-skills:implement #<N>` is the launch prompt. -->
Ticket #<N> (<title>) of spec #<spec>, repo matthew-a-gordon/gnomon-ai.

<!-- A worker with no ticket (the final fixes): replace the first line and the launch paragraph
with a statement that no `/mattpocock-skills:implement` command will arrive, give the branch (the
integration branch, already checked out in the merger worktree), list the findings under Change,
and ask for the lane runs and any named mutation in the report in place of an issue comment. -->

<!-- Orca only. -->
Read the issue with its comments, then end your turn with no further tool calls.
`/mattpocock-skills:implement #<N>` will be typed into this terminal. Do not substitute
`/mattpocock-skills:tdd` plus `/mattpocock-skills:code-review`. The rest of this brief applies once
that command arrives.

<!-- Herdr only. -->
`/mattpocock-skills:implement #<N>` is your first prompt. Do not substitute
`/mattpocock-skills:tdd` plus `/mattpocock-skills:code-review`. The rest of this brief applies to
that run.

<!-- Orca only. -->
Branch: rename yours to `feat/<spec-slug>-t<N>` before you commit. Your worktree starts at the tip
of the integration branch, `feat/<spec-slug>`.

<!-- Herdr only. -->
Branch: `feat/<spec-slug>-t<N>`, already checked out. Your worktree starts at the tip of the
integration branch, `feat/<spec-slug>`.

Change: what the issue says. Read also <spec sections, ADRs, closing comments of the tickets this
one builds on>.

What the coordinator found in the tree, to check and complete yourself:
<!-- One bullet per resolved premise, seam to reuse, trap or decision already taken. -->

Ownership: <files or areas this ticket may edit>.

<!-- Database-touching ticket only. -->
Database: you may run Postgres lanes. Set `GNOMON_TEST_CONTAINER_PREFIX=<prefix>`, and follow
*Postgres lanes* in `docs/agents/orchestration.md`. <Name any lane 3 or 4 run the coordinator has
cleared, or say that you run neither.>

<!-- Ticket with no database need only. -->
Database: none. Start no database and run no lane that needs one. If a check needs one, ask.

<!-- Orca only. -->
Questions: use the orchestration `ask` command from your preamble, then end your turn. A conflict
with an ADR goes into the issue and to the coordinator.

<!-- Herdr only. -->
Questions: ask in your reply and end your turn, so your agent shows `blocked` or `idle` and the
coordinator reads it. A conflict with an ADR goes into the issue and to the coordinator.

<!-- Paste the numbered brief from *Worker briefs* in docs/agents/orchestration.md here, in whole,
with the Spec run values for <review-base> and <finish>. A ticket that changes a measured path also
gets *Timing runs* pasted after it. -->

Acceptance: the issue's acceptance criteria, one commit or more on `feat/<spec-slug>-t<N>`, and the
issue comment. End with a report (on Orca, your `worker_done` summary; on Herdr, your final message)
giving the four fields in *Postgres lanes*: your branch, your time inside database lanes, your total
time and "database stopped: yes".

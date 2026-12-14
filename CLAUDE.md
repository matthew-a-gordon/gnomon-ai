## Agent skills

### Issue tracker

Issues and specs live in GitHub Issues for workandthrive-ai/gnomon-ai, managed with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default labels: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## Commits

Commit subjects and PR titles are Conventional Commits: `type(scope): summary`.

## Dev environment

`mise.toml` pins the tools. Run a command with `mise exec --`, or use a task from `mise tasks`, because a shell may not have mise active. In a new checkout or worktree, run `mise run setup` first.

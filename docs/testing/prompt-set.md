# The prompt set

The prompt set (#47) measures whether the Pipeline's prompts work, which the recorded tests cannot.
It runs hand-labelled cases through the real Pipeline against live models on OpenRouter and scores
four things: Valid-time bounds and precision, Resolution decisions, contradiction labels and whether
a statement repeats a root Edge. It is
on demand and never runs in `cargo test` or in CI.

| File | What it is |
|---|---|
| `crates/gnomon/tests/prompt_set.rs` | The run. It builds only with the `prompt-set` feature. Each case gets a fresh database, runs `add_episode` and reads what the Store holds. |
| `crates/gnomon/tests/prompt_set/grade.rs` | The records, the scores and the thresholds. No model, no database. |
| `crates/gnomon/tests/prompt_set_grading.rs` | The offline tests of the grading code, and a check that the case files are well formed. They run in `cargo test`. |
| `crates/gnomon/tests/prompt_set/cases/*.json` | The hand-labelled cases. |
| `scripts/prompt-set.sh` | Reads the key from a file inside the script's own shell, runs the four sections and the report. |
| `docs/prompt-set/runs/<date>/` | A recorded run: `valid_time.jsonl`, `resolution.jsonl`, `contradiction.jsonl`, `relation.jsonl`, `calls.jsonl` and `report.md`. The runs so far predate the relation section. |

The shape follows prototype 3 (`prototype/llm-formatters`): one run script that appends a record per
case and skips a case it already holds, one grading step over the records, usage and cost taken from
OpenRouter's `usage` field. The grading is Rust here, because the prompts are Rust.

## Running it

```sh
GNOMON_PROMPT_SET_ENV_FILE=/path/to/.env \
GNOMON_TEST_CONTAINER_PREFIX=gnomon-prompt-set \
GNOMON_TEST_PROMPT_SET_OUT=$PWD/docs/prompt-set/runs/<date> \
scripts/prompt-set.sh
```

The file holds `OPENROUTER_API_KEY`. The script sources it and prints nothing from it. A request
holds no key, so `calls.jsonl` holds none. Docker is needed, as for the other database suites.
`GNOMON_TEST_PROMPT_SET_ONLY`, `_LIMIT`, `_BUDGET_USD`, `_MAIN` and `_SMALL` are described in the
header of `prompt_set.rs`. The budget stops the run when the reported cost reaches it, 4 US dollars
unless set. `scripts/prompt-set.sh section valid_time` runs one section.

## What the cases are

All people, companies and cities are made up. The Ontology is three Node Kinds (`person`, `company`,
`city`) and two Edge Kinds (`works_at`, `lives_in`), each with a one-line description.

- Valid time (26 cases): each Episode states one Edge. The label is each bound's start in UTC and
  its precision, or unknown. The cases cover a year, a month, a day and an instant, relative phrases
  against the Reference time ("last March", "yesterday", "two weeks ago", "the first Monday of this
  month"), an end bound, no time stated, a future date and a stated offset.
- Resolution (25 cases): seeded companies, then an Episode that says a new person works at a company
  named in a form the Store does not match exactly. The label is the seeded company's key or `new`.
  The cases cover suffixes, alias matches, a typo-like variant, diacritics, abbreviations, a renamed
  company, homonyms that are different companies and a name that fits two seeded companies.
- Contradiction (25 cases): a seeded Edge with a Sentence, then an Episode with a new statement. The
  label is the model's label for the pair, taken from its reply. After the call the case also
  probes whether the old and the new Edge hold at given instants, which checks what the code did with
  the label. Cases 16 to 25 test the starts-before rules of `contradict.rs`.

- Relation (24 cases, `relation.json`, #434): a seeded root Edge with a verb and a Sentence, then
  an Episode that states a relation between the same two Nodes, run with no registered Kinds, so both
  Node names and the Edge are of the root Kinds. The label is `repeat` or `new`, and no case's text
  holds the seeded verb, so the model and not the code decides. The cases cover paraphrases, the same
  relation from the other side, endings, other relations between the same two, the same words the
  other way round and a changed relation with a date. Probes check whether the seeded Edge still
  holds. No run has been recorded for this section.

The labels are one author's judgement and need a maintainer's review.

## Thresholds

Set with this ticket, before the first run. A section's score is over its cases.

| Score | Threshold |
|---|---|
| Valid-time bounds (an instant, or unknown, as labelled; two per case) | at least 0.90 |
| Valid-time precisions (two per case) | at least 0.90 |
| Resolution decisions | at least 0.90 |
| Wrong merges, as a share of cases | at most 0.05 |
| Contradiction labels | at least 0.85 |
| Contradiction effects (every probe holds as labelled) | at least 0.85 |
| Relation decisions (`repeat` or `new`) | at least 0.90 |
| Wrong repeats, as a share of cases | at most 0.05 |
| Relation effects (every probe holds as labelled) | at least 0.85 |

The last three are the relation section's, set with #434 before its first run. A wrong repeat cites a
new relation on the old Edge and loses what it said, so it has its own tight limit.

A wrong merge is a mention that went to an existing Node when the label says new, or to another Node.
A wrong split is a mention that made a new Node when the label names an existing one. The wrong merge
is the costly error (ADR-0012), so it has its own tight limit.

## The recorded run, 2026-12-03

- Models: `anthropic/claude-sonnet-5.5` for the main role (mentions, Resolution, Edges,
  contradiction labels) and `anthropic/claude-haiku-5.5` for the small role (Sentences). The
  configuration names no default model. These are the pair its documentation example uses
  (`config.rs`) and the model prototype 3 measured. Both were reached through OpenRouter's
  Chat Completions endpoint, with one call for each request and the Pipeline's own retry budget.
- Date: 2026-12-03. One trial for each case, so a case that is close can flip between runs.
- Cost, as OpenRouter reports it: US$0.42 for the recorded run (US$0.41 Sonnet, US$0.006 Haiku, 260
  calls). A first run on the same day cost US$0.41, and a one-case check US$0.015, so the total spent
  was about US$0.85.
- The first run is kept in `docs/prompt-set/runs/2026-12-03-first/`. After it, one case's text and
  one case were changed, as described under Contradiction. Nothing else changed between the runs.

| Score | Value | Threshold | Met |
|---|---|---|---|
| Valid-time bounds | 1.000 (52 of 52) | 0.90 | yes |
| Valid-time precisions | 1.000 (52 of 52) | 0.90 | yes |
| Resolution decisions | 0.800 (20 of 25) | 0.90 | **no** |
| Wrong merges | 0.000 (0 of 25) | at most 0.05 | yes |
| Contradiction labels | 0.840 (21 of 25) | 0.85 | **no** |
| Contradiction effects | 0.920 (23 of 25) | 0.85 | yes |

The first run scored resolution 0.76, labels 0.833 (24 cases) and effects 0.917, and met the same
thresholds.

### Resolution: not met, and why

Of the 5 wrong splits, 4 were cases where no judgement call ran, because the Store offered no
candidate: `IBM` against `International Business Machines`, `Cafe Muller` against `Café Müller`,
`Meta Platforms` against `Facebook` and `J&J` against `Johnson & Johnson`. Candidates come from the
Store's full-text and trigram search of names, and no embeddings exist yet, so these pairs share no
token the search can find. The prompt never saw them. The fifth, `Orion Logistics Group` against
`Orion Logistics`, was judged `unsure` and so made a new Node, which is the rule for doubt. In the
first run `Saint Mary's Hospital` against `St. Mary's Hospital` went the same way and in the second
it matched, so that case is near the line.

No wrong merge happened in either run, including on the cases built to tempt one (Delta Airlines and
Delta Faucet, Google and Alphabet, Mercury Insurance and Mercury Records, a bare `Orion` between two
Orion companies).

So 0.90 is not attainable until candidates include a semantic match, which the embedding work gives.
The score over the cases that reached a judgement call, or matched exactly, is 20 of 21. The
maintainer may relax the threshold to apply to that set, or keep 0.90 and re-run once candidates use
embeddings. The thresholds in `grade.rs` are unchanged.

### Contradiction: labels 0.84, one case short of the threshold

The 4 misses:

- `con-07`: a Correction about a period that ended before the Reference time. The candidate search
  reads Edges current at the Reference time, so the old Edge was not a candidate and no call ran.
  This is a rule of #33, not the prompt. `con-25` is the same case with an old Edge that is still
  current, and it passes: the Correction covers only the time the two Edges share.
- `con-08`: "never worked at Zenco, works at Vantage Co", with no date. A new Edge with an unknown
  start is never compared, so a retraction by the source cannot happen when the source gives no
  date, although a Retraction needs no date. `con-09`, the same statement with a start, passes.
- `con-06`: the model said `retracted_by_source` where the label is `contradicts_and_wrong`. Both end
  the old Version for the whole time and the effect is right. The two labels overlap when a source
  says "not X, but Y". The first run's text added "the earlier note was a mistake", which made the
  case more of a retraction, so the second run removed that sentence. The model gave the same label.
- `con-20`: the model said `contradicts_and_ended` for two stays that do not overlap
  (Gothenburg 2019 to 2020, Malmo from 2022). The code wrote the right result anyway.

Two of the four are limits of the code's rules. The score with those two cases removed is 21 of 23,
0.91. The maintainer may relax the threshold, or change the rules (see below). The thresholds in
`grade.rs` are unchanged.

## The re-run with vectors, 2026-12-04

Resolution now looks for candidates by vector as well as by text (#23). This run is the first with
an embedder. The Resolution section gives the Pipeline `openai/text-embedding-3-small` through
OpenRouter at 1536 dimensions, and stores a vector for each seeded name and Alias before the Episode
is added, as the embeddings stage would have. `GNOMON_TEST_PROMPT_SET_NO_EMBEDDER` runs the section
without it. The valid-time and contradiction sections have no embedder, as before. The run is kept in
`docs/prompt-set/runs/2026-12-04/`. It used the same models and cases as the run above, one trial for
each case. Its cost, as OpenRouter reports it, was US$0.43, and the embedding calls cost a few
thousandths of a cent.

| Score | Value | Threshold | Met |
|---|---|---|---|
| Valid-time bounds | 1.000 (52 of 52) | 0.90 | yes |
| Valid-time precisions | 1.000 (52 of 52) | 0.90 | yes |
| Resolution decisions | 0.880 (22 of 25) | 0.90 | **no** |
| Wrong merges | 0.000 (0 of 25) | at most 0.05 | yes |
| Contradiction labels | 0.800 (20 of 25) | 0.85 | **no** |
| Contradiction effects | 0.920 (23 of 25) | 0.85 | yes |

Resolution rose from 0.800 to 0.880. The four wrong splits that had no candidate (`IBM`, `Cafe
Muller`, `Meta Platforms`, `J&J`) all reached a judgement call and matched. Every one of the 3 wrong
splits left was judged: no case failed for want of a candidate. They are `res-07` (`Brightwave
Incorporated` against `Brightwave Inc`), `res-09` (`Orion Logistics Group` against `Orion
Logistics`, which was also a miss in the run above) and `res-11` (`Pacific Northwest Railway
Company` against `Pacific Northwest Railway`). In each the model returned `unsure`, which makes a new
Node by the rule for doubt. They are near-identical names that differ by a legal suffix, and the
prompt and the rule were not changed. Still no wrong merge, including on the cases built to tempt one.

The score is now 0.02 short of 0.90, which is one case in 25. Over the cases that reached a
judgement call or matched exactly, it is 22 of 25, so the earlier argument for scoring that set
no longer applies. The thresholds in `grade.rs` are unchanged, and the maintainer decides whether the
suffix cases are a prompt matter or a case-set matter.

Contradiction labels came out 0.800 against 0.840, with the same cases and no change to that code.
`con-05` is the added miss, where the model said `retracted_by_source` and the label is
`contradicts_and_wrong`, the overlap described under Contradiction. The effects score is the same
0.920. This is the run-to-run variation of one trial for each case.

### The starts-before rules of #33

`contradict.rs` sets these by reasoning. Each held in the run, with the case and the label the
model gave:

| Rule | Case | Label | Effect |
|---|---|---|---|
| A new Edge with an unknown start closes nothing | `con-16`, `con-17` | no call | held |
| New Edge starts before the candidate: it ends where the candidate starts | `con-18`, `con-19` | `contradicts_and_ended` | held: the new Edge holds in 2019 and not after the candidate's start, and the old Edge is untouched |
| New Edge starts and ends before the candidate | `con-20` | `contradicts_and_ended`, where the label says `unrelated` | held: both Edges keep their own periods |
| New Edge starts at or after the candidate's end | `con-21` | `contradicts_and_ended` | held: nothing is written to the old Edge, and the new Edge holds |
| New Edge starts inside the candidate | `con-22`, `con-01` to `con-04`, `con-23`, `con-24` | `contradicts_and_ended` | held: the old Edge ends at the new start |
| A Correction covers the time the Edges share | `con-25` | `contradicts_and_wrong` | held: the old Edge is gone in 2017 and holds before and after |
| `same` ends | `con-14`, `con-15` | no call | held, including a Refinement from a year to a day |

The case that is not covered is a new Edge that starts on the candidate's start (`T` equals `F`).
It has no unambiguous label and was left out.

Two limits of the code showed that the rules do not cover. A retraction needs no date but the
unknown-start rule skips it (`con-08`). A past Correction is not found when the old Edge has ended by
the Reference time (`con-07`). Neither is a failure of the starts-before arithmetic.

### Valid time

Every bound and precision was right in both runs, including `last March`, `yesterday`, `two weeks
ago`, `the first Monday of this month`, an instant with and without an offset, a bound left unknown
and an end bound. A model that is told the Reference time and returns a string with a precision is
dated well enough here that the thresholds are met with a margin. For an end such as "until 30 June",
the model gave `2018-07-01` in the first run and `2018-06-30` in the second (`con-07`), so an end
stated as a day is not stable. The Valid-time cases use only ends that name the day the person left.

# Context formats

`context` writes its text with a `Formatter`, built from the typed rows it chose (#42, ADR-0016). Four are built in. A Rust consumer can pass its own with `Pipeline::with_formatter`. A binding or the HTTP API names one of the built-ins and nothing else.

| Name | Shape |
|---|---|
| `markdown` (default) | one Markdown table per Kind |
| `toon` | one flat TOON table per Kind |
| `json_compact` | the rows as a JSON array, no white space |
| `json_pretty` | the rows as an indented JSON array |

A request names a format with `ContextRequest::format`. A request that names none takes the Pipeline's formatter.

Every format carries the same facts. Valid time is two bounds, each with its precision (`unknown`, `year`, `month`, `day` or `instant`), and `uncertain` is a boolean. The JSON formats nest a bound as `{"at", "precision"}`. The two table formats write `valid_from`, `valid_from_precision`, `valid_to` and `valid_to_precision` as columns, and an unknown bound has no instant. Citations appear only when the request asks. In the tables a Citation is `episode/property@place`, and a row's Citations are joined by one space. Episode text is never in the text.

The budget is spent on the format's own text. For each row that Search found, in rank order, `context` formats the rows chosen so far with that row added and counts the result with the `TokenCounter`. A row that makes the text too long is skipped whole. So a table's header is charged to its first row.

## Why Markdown is the default

The default was chosen on token cost. Where two formats cost almost the same, it goes to the one models have seen most.

Prototype 3 (`prototype/llm-formatters`) built one synthetic bi-temporal graph of people, employers and cities, rendered it in several formats and asked Haiku 5.5 90 questions about it. Accuracy did not separate the formats. It was 100% in every format with reasoning on, and between 70.6% and 76.1% in every format with reasoning off, a spread inside the noise. Input tokens did separate them. A flat TOON table per Kind used 65% fewer tokens than pretty JSON. Only one model and one synthetic domain were measured.

#42 counted the input tokens of the four built-ins on that prototype's large data set. The counts are the `prompt_tokens` that OpenRouter reported for Haiku 5.5, mean of the first 30 retrievals (about 57 Versions each, with Citations, and no names for the Edge endpoints, which the data does not have). Each count includes about 20 tokens of fixed prompt.

| Format | Input tokens | Against pretty JSON |
|---|---|---|
| `toon` | 3,545 | -71% |
| `markdown` | 3,707 | -70% |
| `json_compact` | 8,780 | -29% |
| `json_pretty` | 12,382 | baseline |

TOON and Markdown differ by 4%. Models have seen far less TOON than Markdown, so Markdown is the default. Compact JSON costs 2.4 times as much as either table.

These numbers describe one model and one synthetic domain. Re-check the choice on your own model and your own data: render a few real Context results in each format, count the input tokens with your model's tokenizer, and compare the accuracy of the answers you care about. If TOON wins on your model, name it in the request or set it with `Pipeline::with_formatter`.

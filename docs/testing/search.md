# Search

- `crates/gnomon/tests/search.rs` is seam 1 for Search (ADR-0010, ADR-0014, ADR-0015). One call
  returns Versions, Summaries and Communities fused by reciprocal rank fusion, each with its rank,
  distance or score in each branch. The three share one BM25 scale, so a short text holding the word
  ranks before a longer one. A Summary or Community is found by full text and by vector only while
  its Recorded time holds the known-at instant and the valid-at instant is on or after its
  `as_of_valid`: a Search at a past valid-at finds none, a regenerated one is found at a known-at it
  held, and an embedding stored after a regeneration closed it carries the closed Recorded time.
  From a seed with 60 Edges the neighbourhood keeps 50, the five more mentioned and the 45 lowest
  Edge IDs, at depth 1, returns the same results again, and reaches an Edge one step further only at
  depth 2. Seeded from a Company the hub owns, depth 2 keeps the hub's same 50 Edges, the one back
  to the seed among them at depth 1, and no seed is ever a result. Depth 1 is the default, and 0 and
  3 are refused. A `same_as` Edge is followed as any other, and both of its Nodes stay results of
  their own (ADR-0012). With no seeds it expands from the Node the full-text branch found, and a
  Node joined only to Nodes no branch found is not reached. A hub much mentioned and much connected
  never enters the results whatever the signal weights, and is ranked by both signals once a branch
  finds it. The weights move the fused order as their sums say. A branch weighted 0 adds no result,
  and a weight below 0 or not finite is refused. At the signals' default weight a branch's tie-break
  still decides. A caller of one Scope gets the same results, every score, rank and count included,
  after another Scope gains Edges from its Node, Episodes citing them and a Summary of its Node,
  while a caller of both Scopes counts them. A retracted Episode is a mention at a known-at before
  its Retraction and not after, and an Episode that states a value for 2020 alone is a mention at a
  valid-at in 2020 and not in 2025. Erasing a Node removes the search texts, token rows and full
  vectors of its Community and of its Summary in a Scope the caller cannot see, and the counts still
  match the token rows. At the largest `Timestamp` Search finds the open Version, the Summary and the
  Community (#135). The smallest `Timestamp` is out of the range of `timestamptz`, so Postgres
  refuses it with 22008. Three plan tests (#224) read `node` only by key, in the Scope of 60 Nodes
  and 120 Edges the graph plan tests share, with nested loops on and off: the search texts of 3 Node
  Versions and an Edge Version read one index entry of `node` for each Node and one of `edge` for
  the Edge, and probe `sentence` once for each Version; the neighbourhood of an account to depth 2
  probes `node` 31 times, for the seed, each Edge's neighbour and each Node reached, with one entry
  each; and the connectedness of 3 Nodes probes both endpoints of each of their 12 Edges, 24
  entries.
- The same file tests the rule that Search reports an Edge only to a caller who sees both its Nodes
  (#540, ADR-0057). Three Edges of the caller's Scope have a Sentence each, and two of them join a
  Node of billing, which the caller cannot see, one as source and one as target. Their Sentence is
  the shorter, so each ranks above the Edge the caller sees both Nodes of. At a limit of 1, each
  branch must return that one Edge: the full-text branch for a word of one text, for two words that
  no text holds without the other, and for a rare word that prunes a common one, which are its three
  paths that read the search texts, and the vector branch. The fused Search finds no other Edge, and
  a caller of both Scopes finds all three. The branches run as the worker in a transaction, as
  `full_text_search.rs` does.

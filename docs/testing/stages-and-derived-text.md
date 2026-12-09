# Stage records, derived text and the gap listing

The plan tests in [Full-text Search](full-text-search.md) use `support::texts` too.

- `crates/gnomon/tests/stages.rs` is seam 1 for stage records (ADR-0011). A stage writes its output
  and its records in one transaction: a finished graph stage with usage counts and the next stage's
  pending record commit with a Node the transaction creates, and neither shows outside it before the
  commit. Every call that stores a stage's output commits it with the stage record in one
  transaction, and a rollback or a drop saves neither: recording an Episode with its first pending
  record, a Node, an Edge, a Sentence, an embedding, a Summary and a Community, the embedding seen
  through the gap it repairs. A transaction whose output is refused commits nothing, the record and
  an earlier write in it included. A finish whose claim was lost, because the lease of zero expired
  and another claim took the record, fails with `Error::StageClaimLost`, and the output rolls back
  with it. A claim takes a pending record, a retry due now and a running record whose lease expired,
  and no retry due later, no running record under a live lease, and no succeeded or failed record.
  Eight Stores claiming twenty-four records at once never get the same record. A claim on its own
  connection skips the record another claimer holds under its lock and takes the next. Without SKIP
  LOCKED it waits for the lock, and once the holder commits a plain FOR UPDATE skips the record and
  takes the next one too, so the test fails as soon as it sees the claim waiting on a lock in
  `pg_stat_activity`; it asserts no timing. Every lease and retry time is the database's clock, and
  the tests set it with a lease or a retry interval of zero, never by sleeping. Retract Episode
  keeps every stage record and usage count. A caller of another Scope reads, writes and claims none
  of the Episode's records. A stage name, model name or error code that is not an identifier is
  refused. Last, a catalog test reads every column of the `stage_*` tables and fails on any column
  that can hold model output or Episode text: a type outside uuid, the integers, boolean,
  timestamptz, gnomon's enums and a numeric of fixed precision, or a text column that accepts a
  value with a space or one of 129 characters, one more than the longest identifier the tables
  allow, which it probes in a rolled-back savepoint. The one text column exempt is the Episode's
  Scope, part of the foreign key to the Episode. The test adds a `text` column, an identifier column
  of up to 200 characters, a `jsonb` and a `varchar(200)` column in a rolled-back transaction and
  shows the check naming all four.
- `crates/gnomon/tests/summaries.rs` is seam 1 for Summaries and Communities (ADR-0003, ADR-0014,
  ADR-0015). A Summary of a Node is read with its Citations, each with an optional property and
  place, from the valid-at instant it was written for and not before. Regenerating it closes the old
  row, which a read at an earlier known-at instant still finds, and deletes nothing. A Node that an
  Edge of another Scope joins has one Summary in each Scope, and each Scope's caller reads only its
  own. A Citation of an Episode of another Scope the caller sees, of an Episode it cannot see, or
  none at all is refused, and so is a Summary in a Scope or of a Node the caller cannot see. A
  Community is read with its Nodes and Citations, and its regeneration names the Community it
  replaces and closes it. A Node of another Scope is refused as a Community's member even when the
  caller sees it, and so is a Community of no Node. Another Tenant and another Scope read neither.
  Retract Episode changes neither, and a Summary or Community that cites an Episode retracted by
  then is refused at commit, even beside one that stands (#258). Erase Episode removes every
  Summary and Community that cites the Episode, closed or open, and no other. Erasing a Node removes its Summaries in every Scope, one in
  a Scope the worker cannot see among them, and the Communities that hold it, and leaves the Summary
  of a Node the Erasure did not list. Erasing a Scope removes its rows and the Summaries of its
  Nodes in other Scopes. A Node an Erasure would leave bare stays while a Summary that cites another
  Episode names it. A Summary commits with the stage records its transaction writes.
- `crates/gnomon/tests/sentences.rs` is seam 1 for storing a Sentence (ADR-0013). Storing one adds,
  removes and changes no Version row or Recorded time, and the next call finds the Edge Version by a
  word only the Sentence holds while no embedding exists. Inside the storing transaction its words
  are found already, a rolled-back store leaves no Sentence, word or count, and after a commit the
  BM25 counts match the token rows. Storing again replaces the text and its words, and the same text
  again changes nothing. A replaced Sentence's embedding goes: vector Search no longer finds the
  Version by the old vector, the old bits and full vector are gone, and the new Sentence is embedded
  as any other. The full vector stays while another Edge Version or a Node's name uses the same
  text, and only the replaced Version's bits go. A Node Version, another Scope's Edge Version, no
  Version, a Sentence with no word and another Tenant are refused. A Sentence of a closed Version is
  stored and found at a known-at the Version held. A Sentence commits with the stage records its
  transaction writes, and a refused store fails the transaction, which then commits none.
- `crates/gnomon/tests/gaps.rs` is seam 1 for the gap listing. There are four kinds, and one of them
  is a missing embedding, which has its text and the hash of that text and no ID. Each kind is
  listed until it is repaired. An Edge Version without a Sentence is listed for that alone, then the
  Sentence's missing embedding. A Node Version's text and its names and Aliases are listed, as one
  gap where they are the same text. A rename lists the new text and not the name it replaced, whose
  embedding may still be stored. A Node with a current Version and no current Summary is listed,
  then the Summary's missing embedding, and a Community's. A closed row keeps its embedding, and one
  without stays a gap. Two Nodes with one name are one gap, which one embedding fills. A bare Node
  and a retracted Node need no Summary. Of three generations of a Community with drifting members,
  erasing the Episode the current one cites lists the one it replaced, not the first, until its
  Nodes have a current Community again; a write that regroups Nodes, closing a Community and holding
  none of its Nodes, leaves no gap. Erasing an Episode lists every Edge Version it reopened or
  replayed for a Sentence, then the one embedding of the Sentence they share, and nothing once it is
  stored. A Refinement Version is listed for a Sentence, and the same Sentence stored again needs no
  embedding. Every listing is checked to be in the promised order: by kind, then ID, or hash for the
  missing embeddings. The same set lists the same way on every call, and paging with limits of 1, 3,
  4, 13, 16 and 50 gives the same list, each page before the last full and its token the last gap's
  key. Paging with a limit of 4 while every page adds a Node's gaps and repairs a gap ahead of the
  cursor and one behind it lists no gap twice and skips none that was there throughout. A caller of
  both Scopes listing one gets only that Scope's gaps, though the other has three kinds of its own.
  A Scope the caller cannot see, another Tenant and a limit below 1 are refused, and an empty Scope
  lists nothing with no next page. A plan test lists 50 of the gaps of 4,000 Nodes with a Summary
  each, through `support::texts`, with nested loops on and off. The name rows and the search texts
  are each read once for the page, and then by one lookup by key for each gap that takes its text
  from them. The index entries read from each are at most its rows without bits and one for each
  lookup. `list_episode_gaps`, the listing the Sentence and embeddings stages read, names only the
  Edge Versions without a Sentence and the missing embeddings of the Versions one Episode cites,
  never those of another Episode, with the limit applied to each kind, and it refuses a Scope and
  a limit as `list_gaps` does.

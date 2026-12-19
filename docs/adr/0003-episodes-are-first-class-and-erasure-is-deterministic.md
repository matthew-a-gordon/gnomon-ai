---
status: accepted
---

# Episodes are first-class records, and Erasure is deterministic

An Episode is an immutable record of its own, not a Node. A Version, Summary, Community or embedding links to the Episodes it was derived from by Citations, which may name a property and a place in the Episode. The Store offers Retract Episode, which records an Episode Retraction, the finding that nothing the Episode stated ever held, from which on none of its Contributions count, and keeps history readable, and Erase Episode, which physically deletes the Episode, its Citations, every Version cited only by it, and every derived item that cites it, in one transaction. We chose this because erasure on request is a legal obligation for some consumers, and it is simpler and safer to guarantee when a source cannot be edited, resolved or merged like an ordinary Node.

## Considered options

- A vacuum call after Erasure, run as a NOLOGIN role holding `MAINTAIN` on the tables an Erasure touches. Dropped, as the Consequences say.
- Sources as Nodes, with citing Edges to them. Provenance would be traversable by the same functions, but Erasure would have to count Edges, and nothing would stop a source Node being versioned or resolved like any other.

## Consequences

- A Version cited by another Episode survives Erasure, but loses the Citation and every value the erased Episode alone supplied. Its values are recomputed from the Contributions that remain, in closed Versions as well as current ones (ADR-0007).
- Retract Episode records the Episode's `episode_retraction` row and writes no statement (#258). From the row's Recorded time on, the merge counts none of the Episode's Contributions, of values or of its statements, whether or not they were winning when it was recorded, and none of its bound statements. So the current Versions read as an Erasure of the Episode would leave them, and keep doing so at every later write: a value the Episode outranked comes back, and a value of the Episode's that something else outranked then stays withdrawn once that goes. Before #258, Retract Episode wrote a Retraction over each Version that cited the Episode when it ran, and each withdrew the Episode's Contributions only where it covered them (#222). A Contribution outranked at that moment was cited by no Version, so it came back once what outranked it went, and the call that retracted that other Episode was refused.
- Retract Episode retracts a Version that another Episode also cites, not only one cited by the retracted Episode alone (#251), and the Version that replaces it keeps the other Episodes' values. A narrower rule left the Episode's values current wherever another Episode was cited too: on almost every Edge, whose creating Episode keeps supplying `holds`, and on a Version that takes one property from each of two Episodes. A Version stays current when another Episode states every value the retracted one did over the same Valid time, and it keeps its Citation of the retracted Episode, which records that the Episode once supported it. A read marks that Citation as retracted (ADR-0028). Retract Episode reports the Versions current at the call that cited the Episode and that it closed.
- A retracted Episode takes no new Contribution, statement, bound statement or Citation, of a Version, a Summary or a Community (ADR-0028). Retract Episode leaves the Summaries and Communities that cite the Episode as they are, where Erasure deletes them. The Pipeline leaves a retracted Episode out of what a new Summary or Community cites, and a Summary that cites one is regenerated at its next refresh whatever the minimum, so Summaries and Communities come to read as after an Erasure as the Pipeline regenerates them.
- After an Erasure, a Summary or Community that drew on the erased Episode is missing until the Pipeline regenerates it from the remaining Episodes.
- Erasure deletes Search's derived rows in the same transaction (ADR-0010):
  - the search text, with its bits, of every Version it deletes or recomputes and every Summary and Community it deletes;
  - each full vector those texts, or the names below, used that no other row of the Scope uses;
  - the token rows and the BM25 counts they feed;
  - the name and Alias rows.

  A full vector whose text a reopened or replayed Version still has stays (#191). The Pipeline embeds a new recomputed text afterwards. There is no adjacency table to delete from: the neighbourhood branch of Search reads `gnomon.edge` and `gnomon.version` under RLS, through the `edge_source` and `edge_target` indexes, and the Search budgets are measured that way. ADR-0010 has the results, including two runs after #86 that missed one.
- An Erasure is complete at commit, when no role can read anything derived from the erased Episode.
  - Dead tuples and index pages keep copies of the erased bytes until Postgres vacuums the tables, which autovacuum does, or until the operator runs `VACUUM`.
  - gnomon offers no call for it and promises nothing about the bytes on disk, in WAL, in backups or on replicas.
  - Spec #1 asked for a vacuum call after Erasure. It was built and then dropped by the project owner's decision, because it kept a privileged role and code for a physical guarantee the library cannot give. A plain `VACUUM` leaves the bytes in free space and index pages, and skips pruning a page another process has pinned. A transaction that began before the Erasure committed keeps the tuples through `VACUUM FULL` too, and no call reaches WAL, backups or replicas.
- Erasure is not exposed over MCP unless a deployment turns it on.
- Erase Node and Erase Edge keep the Episodes the Node or Edge was derived from, so an Episode's text can still name what was erased (#83). `Caller::list_node_episodes` lists each Episode behind a Node once, with its Scope: those behind its values, statements and bounds and those of every Edge that joins it, those their current and closed Versions cite, and those its current and closed Summaries cite. It leaves out Communities, because they cite Episodes about other Nodes. It runs as the caller, so a caller who cannot read every Scope gets a shorter list. The README's data protection section gives the steps that remove a person: list, erase the Episodes, erase the Node, then remove what is held outside gnomon.

## Amendment: who recorded an Episode (#81)

- An Episode and the row that marks it retracted record who recorded them in `recorded_by`, the value of `gnomon.user_id()` at their insert. The reference function returns the `sub` claim, or null when the claim is missing or empty, and each deployment may replace it. A worker call carries the user it was given as `sub`, so a background job records Episodes for a person.
- A null `recorded_by` is allowed, and gnomon does not refuse the write. No role but the schema's owner may insert the column, so no write call can pass a value.
- Whoever can read the row can read `recorded_by`. Erasing the Episode removes both values, and an Erasure that rebuilds history leaves them as they were on the Episodes that survive.
- A person's edit is an Episode of its own, so a Version, Summary or Community leads to who stated it through its Citations. A write that cites an older Episode shows who recorded that one.
- gnomon does not record who ran an Erasure, registered a Kind, set a merge rule or made any other write. The application logs what it needs (ADR-0024).

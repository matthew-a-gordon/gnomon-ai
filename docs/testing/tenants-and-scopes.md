# Tenants, Scopes and who recorded an Episode

- `crates/gnomon/tests/tenancy.rs` is seam 1 for tenancy modes (ADR-0005): calls that name no Tenant
  in single-tenant and multi-tenant mode, a `gnomon::api` body that names no Tenant running in the
  Tenant of the caller's claims in multi-tenant mode, a Tenant that differs from the claims, the switch to
  multi-tenant mode keeping every row readable under the former default Tenant, a second switch
  changing nothing, and a switch granted to another role, which needs UPDATE (mode, switched_at) and
  then cannot switch back.
- `crates/gnomon/tests/writable_scopes.rs` is seam 1 for writable Scopes (#81). With a deployment's
  `gnomon.writable_scopes()` that reads a claim, every write function refuses, with
  `Error::Forbidden` (`insufficient_privilege`) and a message that the Scope is read-only, a Scope
  the caller may read and not write: recording an Episode, creating and writing Nodes and Edges,
  Corrections, bound statements, Ends of validity, Retractions, Retract Episode, stage records and
  claims, Summaries, Communities, embeddings of each kind of text, Sentences and the four Erasures.
  Nothing in that Scope changes, and a claim that names no Episode claims none of its records. An
  Edge and a Summary in a writable Scope about a Node in the read-only one succeed. Erasing a Node
  of a writable Scope removes an Edge and a Summary of it in the read-only Scope. A deployment whose
  `gnomon.allowed_scopes()` and `gnomon.writable_scopes()` read a membership table through a definer
  function of its own reads, writes and erases as the table says, and a worker still reads and
  writes its own Scope from its claims.
- `crates/gnomon/tests/recorded_by.rs` is seam 1 for who recorded an Episode (#81, ADR-0003).
  `recorded_by` holds the `sub` claim for an end user, the user given to `as_worker`, and null for a
  worker given none or claims with no `sub` or an empty one. A Retraction records when and by whom.
  No caller role, and not the writer role, may insert or update the column. A deployment's own
  `gnomon.user_id()` is used, and an Erasure that rebuilds history leaves an Episode that survives
  as it was, its Retraction included.

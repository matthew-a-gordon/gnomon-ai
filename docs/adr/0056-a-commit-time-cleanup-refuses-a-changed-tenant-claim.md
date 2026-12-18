---
status: accepted
---

# A commit-time cleanup refuses a changed Tenant claim

Three functions finish a transaction's work at commit: the count apply of `apply_search_count_delta`, `forget_gap_failure` and `request_maintain_after_erasure`. Each runs as a definer or as the eraser, and each reads its rows under the claims set at commit. A caller can change those claims after its write (#75). If the Tenant claim then differs from the Tenant of the row that fired the trigger, row security hides every row the function needs. The function finds nothing, returns, and the commit succeeds. The count changes stay committed and unapplied, and the Scope's word counts or its gap failures stay wrong. Each of the three now compares the Tenant of the row that fired it with the Tenant claim at commit, and raises when they differ. The transaction rolls back, so no half-finished work is left behind. One helper function holds the comparison.

A change of the Scope claim alone does not refuse. The policies these three functions run under do not test Scope, and a transaction that changes its Scopes before commit has committed on purpose since #75. The vector cleanup is stricter, because it must be able to see the Scope of a full vector to check it. It keeps its own rule.

## Considered options

- Refuse any changed claim in every commit-time function, as the vector cleanup does. This breaks the commit after a Scope-only change that `sql_boundary.rs` asserts, and it refuses work that loses nothing.
- Keep the silence. A raw SQL caller then leaves count changes committed and unapplied. Search ignores them, because it reads only its own transaction's changes, but Resolution reads every change row of the Tenant and counts them for good.
- Let the three functions ignore the claims at commit. Their roles would see more rows, which is a security change and not a fix.

## Consequences

- The two invoker checks at commit, `write_of_retracted_episode_check` and `community_member_exclusive`, are unchanged. They guard against a concurrent write, not against a caller, and ADR-0024 already says that a commit check read under the caller's claims can be passed by changing them.
- A test lists the deferred triggers from the catalog. For each cleanup it changes the Tenant claim before commit and expects the refusal. A new commit-time cleanup that lacks the check fails that test.
- ADR-0024 is unchanged: someone who holds the login role can still choose any Tenant.

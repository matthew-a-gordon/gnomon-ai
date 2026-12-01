# A cited source for btree_gist on each host

ADR-0023 will not collect a separate source for `btree_gist` on every host it names.

## Why this is out of scope

The first migration file creates the extension when it is missing, so a host without it fails when the migrations are applied, before any data exists. `btree_gist` ships with PostgreSQL's own contributed modules. Eight citations would need checking again as hosts change, and no decision depends on them.

## When to reconsider

- A host in ADR-0023 turns out not to offer `btree_gist`.

## Prior requests

- #111: "ADR-0023 cites no per-host source for btree_gist"

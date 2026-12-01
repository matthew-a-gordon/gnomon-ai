# Tests for write checks no Store function can reach

The merge check that every Version it opens is cited, and the `citation_check_insert` and `derived_check_insert` triggers, stay as a second line of defence. They get no tests of their own.

## Why this is out of scope

No function a caller can execute breaks the rules they check, and tests show that every write path commits cited Versions. A test has to act as the role that owns the write functions, and the merge check can only be reached by adding a test trigger that drops Citations. Such tests would guard code that no caller can exercise.

## When to reconsider

- A change gives a caller, or a new write function, a way to reach one of these checks.
- One of the checks is changed or removed.

## Prior requests

- #113: "Three write checks cannot be reached by any Store function"

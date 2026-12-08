# The recorded model client

`RecordedClient` (`crates/gnomon/src/model/recorded.rs`) is a `ModelClient` for tests. It replays
replies stored in a directory, so a replay needs no key and no network. The recordings hold replies
a live model gave. The scripted model clients in the Pipeline's suites give answers written in the
test.

## How a request finds its recording

A recording is a JSON file in the client's directory, named `<hash>.json`. The hash is the SHA-256
of the request's role, prompt (its instructions and messages) and schema, with every object's keys
sorted so that the name does not change with serde_json's `preserve_order`. The file holds the reply
and a copy of the request. The copy is for the reviewer, so a changed prompt shows in a diff. Only
the file's name finds a recording.

A request with no recording panics. It does not return an error, so a test that expects a call to
fail cannot pass because its recording is missing. The message names the role, the file that would
hold the recording and how to record it.

A request holds no key, so a recording holds none. It does hold the Episode text the Pipeline sent,
so record only made-up Episodes.

## Recording again

`RecordedClient::open(directory, live)` replays, unless `GNOMON_TEST_RECORD` is `1`. Only the value
`1` records: unset, `0` and any other value replay. `live` returns the model to record from, and it
is not called when the client replays, so a replay needs no configuration or key.
`RecordedClient::replay` and `RecordedClient::record` ignore the flag.

To record a test again:

```sh
GNOMON_TEST_RECORD=1 cargo nextest run -E 'test(<the test>)'
```

Set the variables that hold the models' keys before the command. A key in the command itself stays
in the shell's history.

Each request then goes to the live model, and its reply replaces the stored one:

- A failure is returned and not stored.
- A request sent again through the same client gets the reply just stored, as it does on a replay.
- The client holds a lock while the live model replies, so recording sends one request at a time.
- Give each test its own directory. Two tests that send one request would replace each other's
  reply.
- A recording whose request no test sends any more stays. Delete the directory's files before you
  record again, then review the change.

`Models` is itself a `ModelClient` that sends a request to the client of its role. So one
`RecordedClient` records both roles of a deployment, and a test builds
`Models::new(client.clone(), client)`. The test in `models.rs` builds its live `Models` from the
configuration, so name each role's `adapter`, `base_url` and `model` in `GNOMON_MODELS__` variables,
such as `GNOMON_MODELS__MAIN__MODEL`, and name the variable that holds its key in
`GNOMON_MODELS__MAIN__API_KEY_ENV`. The configuration's environment overlay leaves every variable
that starts with `GNOMON_TEST_` alone, so `GNOMON_TEST_RECORD` is not read as a setting.

## The tests

- `crates/gnomon/tests/models.rs` is seam 1 for the chat model roles (#27). Nothing in it needs a
  database, a key or a network. One test reads the recordings checked in under
  `crates/gnomon/tests/recordings/models`: a call to the main role returns the recorded reply as
  its type. The others check the client. A missing recording fails the test and says how to record
  it. A recording is found by role, prompt and schema alone, and a change to any one of the three
  gives a request its own recording. Recording again replaces the stored reply and stores no
  failure. Only the flag's value `1` makes an opened client record, which a test shows in a process
  of its own, where it can set the variable. It also checks `UsageMeter` and the text of a status
  error, and, against a socket on the loopback address, that a configured model follows no
  redirect, says why it cannot be reached and says when a reply filled the context window. The rest
  of the file uses a scripted model and covers
  `Models::call`: each call goes to its role unless the configuration names another, a transient
  failure is retried after a wait that doubles up to its limit, and a call and its repair share one
  attempt budget. A refusal or a refused request is never retried. A reply that breaks a bound is
  repaired once, with the violation in the repair's message, and a repair that breaks a bound too
  fails the call. Each keyword of the profile of ADR-0002 that a reply is checked against has a
  value that satisfies it and one that breaks it, and a violation is logged without repeating
  anything the model wrote. The repair is told every violation, except those the limits on a
  repair's length leave out.
- `crates/gnomon/tests/config.rs` is seam 1 for the deployment configuration (#27): a TOML file or a
  dict, with `GNOMON_` environment variables laid over it. Nothing in it needs a database or a
  network. Each test passes its own variables, except the one that reads a process's, which starts a
  process to set them in. A TOML file and a dict give the same configuration. A variable replaces
  the value at its path, and one that names no key fails, with the error naming it. A variable that
  starts with `GNOMON_TEST_`, such as `GNOMON_TEST_RECORD` and `GNOMON_TEST_IMAGE`, is left alone,
  and so is `GNOMON_DATABASE_URL`. No configuration error repeats a value, and each role reads its
  key from the variable it names. The server, pool and queue timing sections have defaults and take
  a file, a dict and the overlay.

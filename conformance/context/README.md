# Context conformance tests

Test cases that do not depend on any language or implementation, so different
approaches can be compared on the same inputs.

| Path | Holds |
|---|---|
| `schema/context_test.proto` | The contract: cases, requests, responses, faults |
| `cases/**/*.textproto` | Correctness cases |
| `perf/*.textproto` | Generated workloads for timing |
| `subjects.textproto` | Implementations that run as their own process |
| `subjects/` | Their source |

The Rust runner is `crates/bridge-conformance`.

```sh
cargo test -p bridge-conformance -- --nocapture            # pass/fail matrix
cargo test -p bridge-conformance --release -- --nocapture  # with useful timings
```

## Add a case

Add a `cases { ... }` block to a file under `cases/`. Each needs a unique name,
an interface, and at least one `expect`; every `expect` must name a result. It
runs on every implementation of that interface with no Rust changes.

## Add an implementation

- **Rust:** implement `Subject` and add it to `builtin()` in
  `crates/bridge-conformance/src/subjects.rs`.
- **Any other language:** add it to `subjects.textproto`. It reads one JSON
  message per line on stdin (the protobuf JSON mapping with proto field names):
  a `Setup`, then `Request`s. It writes one `Response` line for each `Request`.
  `subjects/cache.py` is a complete example. A reply that takes more than 10
  seconds fails the case. Timeouts, early exits and unreadable output are
  reported with the exit status and the end of stderr.

Implementations must take time from `Request.now_ms`, never the wall clock.

## Add a fault or an interface

Add the value or message to the `.proto`. A fault is simulated by each
implementation's dependencies and listed in its `supports`; implementations
that do not list it show as skipped, and a case nobody can run fails the build.

## Timings

Timings are printed, never asserted, so a slow machine cannot turn CI red.
Out-of-process timings include the pipe round trip, so compare them only with
each other.

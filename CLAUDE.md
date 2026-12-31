Read @AGENTS.md

The rest is deliberately not imported — open it only when the work calls for it.

- `FOLLOW_STREAM.md` — before touching the `--follow-stream` protocol or its
  record shapes. `shorthand-core` is a live consumer, and the protocol has
  already shipped a field addition without a version bump that silently dropped
  every event downstream.
- `REQUEST_SOCKET.md` — before touching the request socket (credentials,
  `http.fetch`, `ws.*`) or its wire contract. `shorthand-core` and the Obsidian
  plugin are live consumers; new methods and fields are advertised through
  `capabilities`, and `protocol` bumps only for incompatible framing.
- `BUILD.md` — before build, packaging, or platform-specific work, and for
  running the CI workflows locally with `act`.
- `SIGNING_AND_UPDATES.md` — before anything touching release signing or the
  updater.
- `src-tauri/msix/README.md` — before building the Microsoft Store package or
  publishing an update to the Store.
- `BRANDING.md` — before renaming, or when a change touches user-visible naming
  inherited from upstream Handy.
- `TELEMETRY.md` — before touching `src-tauri/src/shorthand/telemetry.rs`,
  the consent step, or any log or error message that could reach Sentry. It
  is the user-facing promise of what is and is not sent; a change that makes
  it untrue is a privacy bug, not a docs bug.
- `docs/FRONTEND_TESTING.md` — before adding or changing frontend tests.
- `docs/review/test-coverage.md` — before reviewing whether a change is tested.
- `docs/review/llm-evals.md` — before reviewing a change to LLM post-processing.

# Nova history integration fixture

Run from a checkout containing both the ordinary-history store and UI:

```sh
cargo build --manifest-path scripts/fixtures/nova-history-ipc/Cargo.toml
NOVA_HISTORY_FIXTURE="$PWD/scripts/fixtures/nova-history-ipc/target/debug/nova-history-ipc-fixture" \
  CHROMIUM_PATH=/usr/bin/chromium node scripts/thread-history-paging.ui.test.mjs
```

If you use a custom Cargo target directory, point `NOVA_HISTORY_FIXTURE` to its binary.
The fixture creates a temporary SQLite database with two synthetic transcripts, closes and
reopens it, and feeds the real Nova ChatView/store through a test-only stdio bridge.
No real profile, Tauri process, provider, or Starlink server is used.

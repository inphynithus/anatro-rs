# anatro-rs

This Rust library and CLI locate intros and outros in episodes by matching
reference audio. These instructions apply throughout the repository.

## Build and verify

Use the Rust toolchain pinned in `rust-toolchain.toml` (edition 2024). The linker
needs native Chromaprint (`libchromaprint-dev` on Debian/Ubuntu).

Run these checks from the repository root for Rust changes. Test both builds
because enabling `dev` changes the CLI.

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo test --all-features
```

- Use `cargo test domain::matcher` for a quick matching regression check.
  Add unit tests beside the implementation and cross-module or CLI tests in
  `tests/`. Use synthetic fingerprints or PCM for deterministic tests.
- For CLI changes, compare `cargo run -- --help` and
  `cargo run --features dev -- --help`. Keep `debug` and `sample-extract`
  behind `dev` in both `src/cli.rs` and `src/main.rs`. Update `README.md` when
  user-facing behavior changes.
- Build the production binary with `cargo build --release` (default features).
- On Linux, set `XDG_CONFIG_HOME` to a temporary directory for manual scans
  and cache tests. The application creates presets and cache files under
  the user's configuration directory.

## Audio pipeline

- Define media operations as traits in `src/domain/traits.rs`. Implement them
  in `src/infrastructure/`. Keep decoding and resampling (Symphonia and Rubato),
  Chromaprint calls and fine correlation out of the sliding window matcher.
- Preserve the typed stages in `src/domain/pipeline.rs`. Consume the previous
  state when transitioning stages and borrow large buffers for inspection.
  Keep episode-level parallelism in `Scanner::run_scan` and respect `--threads`.
- Resolve the zero-based audio track index once on the reference, then map it
  to each file's own track ID. Avoid interactive prompts in Rayon workers.
  Directory scans select MKV and MP4 files. Check decoder support before
  promising a particular codec.
- Keep units explicit. Coarse matches are fingerprint indices. Convert them
  with `TICK_DURATION` from `src/domain/matcher.rs`. Fine matching returns a
  signed lag in samples at 11,025 Hz. Include the search window and segment
  offsets exactly once when converting back to episode time. Test nonzero
  segment starts and matches at the edges of a window.

## CLI and cache compatibility

- Keep JSON stdout free of diagnostics. `scan --json` bypasses cache reads
  and writes. `scan --force` skips reads but still writes unless JSON is enabled.
  `check --json` reads the cache and exits with status 1 on a miss.
- Review `src/domain/kvfs.rs`, `src/domain/scanner.rs`, the `check` handler in
  `src/main.rs` and the mpv reader in `scripts/anatro.lua` together when
  changing cache behavior.
- Hash the filename including its extension with FNV-1a 64 and encode it as
  16 uppercase hex digits. Preserve the tab-separated field order
  (`intro_start`, `outro_start`, `intro_duration`, `outro_duration`), the
  `-` marker for missing values and the temporary-file rename on completion.

## Rust and Git conventions

- Use `DomainError` with `thiserror` for domain failures and `anyhow` with
  context at application boundaries. Propagate errors with `?`. Avoid
  `unwrap()`, `expect()` and `panic!` in production. Release builds abort on panic.
- Prefer safe Rust. Explain the invariants of any necessary unsafe block in
  a `// SAFETY:` comment. Document public APIs with `///`, including units
  and error conditions. Keep new dependencies minimal.
- When committing, follow Conventional Commits, for example
  `fix(scanner): preserve cached outro during intro scan`.

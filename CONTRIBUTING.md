## General conventions

### Correctness over convenience

- Model the full error space—no shortcuts or simplified error handling.
- Handle all edge cases, including race conditions, signal timing, and platform differences.
- Use the type system to encode correctness constraints.
- Prefer compile-time guarantees over runtime checks where possible.

### User experience as a primary driver

- Provide structured, helpful error messages that can be rendered with an appropriate library at a later stage.
- Make progress reporting responsive and informative.
- Maintain consistency across platforms even when underlying OS capabilities differ. Use OS-native logic rather than trying to emulate Unix on Windows (or vice versa).
- Write user-facing messages in clear, present tense: "Frobnicator now supports..." not "Frobnicator now supported..."

### Pragmatic incrementalism

- "Not overly generic"—prefer specific, composable logic over abstract frameworks.
- Evolve the design incrementally rather than attempting perfect upfront architecture.

### Production-grade engineering

- Use type system extensively: newtypes, builder patterns, type states, lifetimes.
- Use message passing or the actor model to avoid data races in concurrent code.
- Test comprehensively, including edge cases, race conditions, and stress tests.
- Pay attention to what facilities already exist for testing, and aim to reuse them.
- Getting the details right is really important!

### Documentation

- Use inline comments to explain "why," not just "what".
- Don't add narrative comments in function bodies. Only add a comment if what you're doing is non-obvious or special in some way, or if something needs a deeper "why" explanation.
- Module-level documentation should explain purpose and responsibilities.
- **Always** use periods at the end of code comments.
- **Never** use title case in headings and titles. Always use sentence case.
- Always use the Oxford comma.
- Don't omit articles ("a", "an", "the"). Write "the file has a newer version" not "file has newer version".

## Development environment

A `flake.nix` is provided for Linux development. Use `nix develop` to get a shell with all required system dependencies (ALSA, and a `dbus-daemon` for the test of the media controls, which is skipped without one). The shell intentionally does not build the binary, so bring your own Rust toolchain (e.g. via rustup). The `--all-features` checks below require these dependencies, so run them inside `nix develop`:

```sh
nix develop --command cargo clippy --workspace --all-targets --all-features -- -D warnings
nix develop --command cargo test --workspace
```

The `--no-default-features` checks do not require ALSA and can be run outside of `nix develop`, but on x86_64 Linux they still need clang and lld installed, as `.cargo/config.toml` links with them.

The flake also exposes the binary itself: `nix build .#blackbird` builds it, `nix run .` runs it, and `overlays.default` lets you include blackbird in a wider Nix configuration.

## Code style

### Rust edition and linting

- Use Rust 2024 edition.
- Ensure the following checks pass at the end of each complete task (you do not need to do this for intermediate steps):
  - `cargo fmt --all -- --check`
  - `nix develop --command cargo clippy --workspace --all-targets --all-features -- -D warnings`
  - `cargo clippy --workspace --all-targets --no-default-features -- -D warnings`
  - `cargo clippy -p blackbird-subsonic --all-targets --no-default-features -- -D warnings` (the workspace checks unify features, so they never build `blackbird-subsonic` without `opensubsonic`)
  - `nix develop --command cargo test --workspace`
  - `cargo test --workspace --no-default-features`

### Type system patterns

- **Builder patterns** for complex construction
- **Type states** encoded in generics when state transitions matter
- **Lifetimes** used extensively to avoid cloning (e.g., `TrackLine<'a>`)
- **Restricted visibility**: Use `pub(crate)` and `pub(super)` liberally

### Error handling

- Do not use `thiserror`. Instead, manually implement `std::error::Error` (and `std::fmt::Display`) for a given error `struct` or `enum`.
- Group errors by category with an `ErrorKind` enum when appropriate (e.g., `ConfigErrorKind`).
- Provide rich error context using structured error types.
- Two-tier error model:
  - Expected errors: user and external errors (a bad config, an unreachable or misbehaving server), modelled as structured error types and reported to the user.
  - Internal errors: Programming errors that may panic or use internal error types.
- Error display messages should be lowercase sentence fragments suitable for "failed to {error}".

### Async patterns

- Do not introduce async to a project without async.
- Use `tokio` for async runtime (multi-threaded).
- Use async for I/O and concurrency, keep other code synchronous.

### Module organization

- Use `mod.rs` files to re-export public items.
- Keep module boundaries strict with restricted visibility.
- Use `#[cfg(unix)]` and `#[cfg(windows)]` for conditional compilation.
- **Always** import types or functions at the very top of the module, with the one exception being `cfg()`-gated functions. Never import types or modules within function contexts, other than this `cfg()`-gated exception.
- It is okay to import enum variants for pattern matching, though.

### Configuration and shared settings

The `blackbird-client-shared` crate defines configuration structs (e.g., `Layout`, `Style`) shared across all clients. All clients read the same `config.toml`.

When a client needs a setting that only it uses, create a wrapper struct in the client that embeds the shared struct via `#[serde(flatten)]` and adds the client-specific fields. For example, the TUI defines its own `Layout` that flattens `blackbird_client_shared::config::Layout` and adds `use_terminal_background`. This keeps the shared crate focused on truly shared fields while letting each client extend the same TOML section with its own settings.

- Embed shared structs with `#[serde(flatten)]` in client-specific wrapper types to extend them.
- Use `#[serde(default)]` on new fields so they are backwards-compatible.
- Include `#[serde(flatten)] pub extra: toml::Table` catch-all fields in wrapper structs. This preserves unknown fields from other clients during roundtripping, so saving config from one client won't lose settings only used by the other.

### Memory and performance

- Use `Arc` or borrows for shared immutable data.
- Use `smol_str` for efficient small string storage.
- Use `smallvec` for collections that are usually small, to avoid heap allocations in the common case.
- Careful attention to cloning referencing. Avoid cloning if code has a natural tree structure.
- Stream data (e.g. iterators) where possible rather than buffering.

## Testing

### Testing tools

- **proptest**: For property-based testing.
- **insta**: For snapshot testing.
- **blackbird-test-support**: For a mock Subsonic server, canned response envelopes, and temporary directories.

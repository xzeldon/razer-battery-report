# razer-battery-report

A tray app that shows the battery level of wireless Razer mice, with a CLI in the same binary.
Windows first; Linux and macOS come later, so every OS-specific call stays in
`crates/razer-battery-report/src/platform/`.

## Local Overrides

Read @AGENTS.local.md

## Context loading

- Before you add a mouse or change a catalog entry, read "Adding a mouse" in `CONTRIBUTING.md`.
- Before you make a release, read `docs/releasing.md`. The release tag is signed with the
  maintainer's key, so an agent stops after the `cz bump --dry-run` preview and hands over the
  remaining commands.

## Rules

- **Minimalism.** For the user the app does one thing: show the mouse battery. Settings live in
  the tray menu; a new feature needs a reason a normal user would notice.
- `razer-hid` is a standalone library for other projects too: it never knows about the tray,
  config, logging setup or notifications.
- Notification rules live only in `monitor.rs`, a pure function from readings to events.
- Code outside `platform/` carries no `#[cfg(target_os)]` and no `unsafe`. Each `unsafe` block in
  `platform/` has a `// SAFETY:` comment.
- **openrazer is the source of truth** for product ids, transaction ids, interface numbers,
  response waits and command bytes (<https://github.com/openrazer/openrazer>, `driver/`). When a
  value here or in a PR disagrees with openrazer, openrazer wins.
- Devices are data in `crates/razer-hid/src/catalog.rs`, one entry per USB product id. A new
  mouse is a new entry, never a new `match` arm elsewhere. Only mice are in scope.
- **One physical mouse is one device**, identified by the serial number the mouse reports over the
  protocol (class `0x00`, id `0x82`). The USB descriptor serial belongs to the dongle or cable
  and is never used for identity.
- Config, logs and any other state go to the OS's standard per-user directories, resolved
  through the `directories` crate.
- **No traces after uninstall.** Every file, registry value or autostart entry the app creates
  is listed in `paths.rs` or `platform/` and removed by `cleanup.rs`. Installers and package
  managers only call `razer-battery-report cleanup [--all]`.
- Mark new code paths with `profiling::span!("subsystem: what")`; the macro expands to nothing
  in normal builds.

## Code style

- Every type and every function whose behaviour is not obvious from its name carries a `///`
  comment saying what it is for and what a caller has to know. One or two plain sentences.
- Module order: `use` block, `const`s, types, impls, private free helpers at the bottom.
- Traits are imported anonymously: `use anyhow::Context as _;`.
- Use let-else and return early. A two-arm choice on a bool is
  `match flag { true => …, false => … }`.
- Magic numbers become module-level `const`s with a name that says what they mean.
- A local `#[allow]` sits on the narrowest item with a comment saying why. A complex type gets a
  module-local `type` alias rather than `allow(clippy::type_complexity)`.
- Errors: `razer-hid` returns its own `thiserror` enum, so callers can tell a sleeping mouse
  (`Timeout`) from a real failure. The binary uses `anyhow::Result` with lowercase context:
  `.context("cannot read config")`.
- Logs are prefixed by subsystem and use the same voice:
  `log::warn!("poller: cannot read battery of {name}: {error}")`.
- A poisoned mutex is recovered with `.lock().unwrap_or_else(PoisonError::into_inner)`, never
  unwrapped.
- Dependencies are declared once in the root `[workspace.dependencies]` and pulled in with
  `workspace = true`.

## Tests

Pure code is tested: report encoding and CRC, the catalog's invariants, discovery grouping over a
mock transport, `monitor`, config parsing. Protocol tests use real byte captures as fixtures.
Hardware behaviour is checked by hand on a real mouse; name the mouse and the connection in the
PR.

## Commits and pull requests

Conventional Commits: `type(scope): description`, imperative, lowercase, no trailing period.
Scopes: `hid`, `catalog`, `tray`, `cli`, `config`, `ci`, `deps`. Pull requests are
squash-merged, so the PR title follows the same format. Commit subjects become the release
notes, so a subject reads as a line a user understands.

A commit has a body only when a reader of the diff would miss the reason or an important
consequence, at most 4 lines. Link the issue that a commit or PR works on with a trailer:
`Closes #N` when it completes the issue, `Refs #N` otherwise.

A PR body is one heading, one list and the issue trailers:

```markdown
## Summary

- add razer viper v3 pro to the device catalog
- keep showing the last battery level while the mouse sleeps

Closes #12
```

Bullets are lowercase, imperative, one line each, and describe behaviour rather than files.

## Checks

Run before you finish:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
actionlint && zizmor .github/workflows   # after a change in .github/
```

# razer-battery-report

A tray app that shows the battery level of wireless Razer mice, plus a CLI in the same binary.
Cargo workspace, edition 2024, resolver 3. Windows first; Linux and macOS come later, so
platform code stays behind one boundary.

## Crate layout

```
crates/
  razer-hid/              library: Razer HID protocol, device catalog, discovery, battery queries
  razer-battery-report/   binary: CLI, tray, notifications, config, logging
```

Dependency direction is strict: `razer-battery-report → razer-hid → hidapi`. `razer-hid` is a
standalone library for other projects too, so it never knows about the tray, config, logging
setup or notifications.

Inside the binary:

- `main.rs` picks the mode: a subcommand or flag runs the CLI, no arguments starts the tray.
- `monitor.rs` is a pure function from readings to events (connected, disconnected, low,
  critical, full). Notification rules live there and nowhere else.
- `platform/` holds every OS-specific call (autostart, console attach, opening a file, the
  clipboard). Code outside `platform/` is OS-agnostic and carries no `#[cfg(target_os)]`.

## Rules

- **Minimalism.** For the user the app does one thing: show the mouse battery. Settings live in
  the tray menu; a new feature needs a reason a normal user would notice.
- **openrazer is the source of truth** for product ids, transaction ids, interface numbers,
  response waits and command bytes (<https://github.com/openrazer/openrazer>, `driver/`). When a
  value here or in a PR disagrees with openrazer, openrazer wins.
  `scripts/list-openrazer-mice.py <checkout>` prints those values for every battery mouse.
- **Devices are hardcoded** in `crates/razer-hid/src/catalog.rs`, one entry per USB product id.
  Adding a mouse is a data-only change: a new entry, never a new `match` arm elsewhere. A mouse
  that openrazer does not know yet may still be added when its values were confirmed on the
  hardware; its entry carries a comment naming who tested it and on which connection. Only mice
  are in scope; keyboards share the protocol and may join later.
- **Catalog fields mirror the script's JSON** (`pid`, `name`, `tid`, `interface`, `wait_us`,
  `charging`, `serial`, `serial_tid`), so a future CI job can diff openrazer against the catalog.
  Rename a field in both places or neither.
- **One physical mouse is one device.** Endpoints are grouped by the serial number the mouse
  reports over the protocol (class `0x00`, id `0x82`). The USB descriptor serial belongs to the
  dongle or cable and is never used for identity.
- **Standard per-user paths only.** Config, logs and any other state go to the OS's standard
  per-user directories, resolved through the `directories` crate.
- **No traces after uninstall.** Every file, registry value or autostart entry the app creates
  is listed in `paths.rs` or `platform/` and removed by `cleanup.rs` (the `cleanup` command).
  Installers and package managers only call `razer-battery-report cleanup [--all]`; they never
  carry their own list.

## Building and checks

```sh
cargo run --locked --package razer-battery-report
cargo fmt --all
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
pwsh scripts/windows/build-installer.ps1   # portable exe + installer in dist/, needs Inno Setup 6
cargo build --profile profiling --features razer-battery-report/profile-with-tracy-ondemand
actionlint                                 # after a change in .github/
zizmor .github/workflows                   # after a change in .github/
```

Profiling builds connect to the Tracy profiler v0.14.1, the version `tracy-client` speaks. Run
the exe as administrator so Tracy also gets CPU sampling and context switches. Mark new code
paths with `profiling::span!("subsystem: what")`; the macro expands to nothing in normal builds.
The `profile-with-tracy` features never go into a release: Tracy's C++ part is BSD-3-Clause,
which `about.toml` does not accept.

Clippy runs with `pedantic` and stays clean, `--all-targets` included. Lint levels live in the
root `Cargo.toml` under `[workspace.lints]`. A local `#[allow]` sits on the narrowest item and
carries a comment saying why. A complex type gets a module-local `type` alias rather than an
`allow(clippy::type_complexity)`. `unsafe` is allowed only in `platform/`, each block with a
`// SAFETY:` comment.

The release workflow generates `THIRD-PARTY.md`, the licences of every crate in the exe, with
`scripts/generate-notices.py`, passes it to `build.rs` through `THIRD_PARTY_NOTICES` to embed
it in the exe, and attaches it to the release; it is not committed. Other builds embed a
placeholder. A dependency whose licence is not in `about.toml`'s `accepted` list fails CI.

## Code style

- Every type and every function whose behaviour is not obvious from its name carries a `///`
  comment saying what it is for and what a caller has to know. One or two plain sentences.
  Every public item of `razer-hid` is documented (`missing_docs` is on there).
- Module order: `use` block, `const`s, types, impls, private free helpers at the bottom.
- Traits are imported anonymously: `use anyhow::Context as _;`.
- Use let-else and return early. A two-arm choice on a bool is
  `match flag { true => …, false => … }`.
- Magic numbers become module-level `const`s with a name that says what they mean.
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
mock transport, `monitor`, config parsing. Tests are a `#[cfg(test)] mod tests` at the bottom of
the file they cover. Protocol tests use real byte captures as fixtures. Hardware behaviour is
checked by hand on a real mouse; say which mouse and which connection you tested in the PR.

## Commits

Conventional Commits: `type(scope): description`, imperative, lowercase, no trailing period, no
body. Scopes: `hid`, `catalog`, `tray`, `cli`, `config`, `ci`. The maintainer commits straight
to `master`; pull requests are squash-merged, so the PR title becomes the commit subject and
follows the same format. Release notes (`scripts/release-notes.py`) group the commit subjects
since the previous release by type: breaking changes, `feat`, `fix`, then the rest, leaving out
`build`, `chore`, `ci`, `style` and `test`. A subject reads as a line a user understands. There is no hand-written changelog and no hand-written release notes.

## Releases

Both crates share one version, `[workspace.package] version` in the root `Cargo.toml`. Releases
are made straight on `master`, without a pull request, with Commitizen (`.cz.toml`):

1. Check that the tree is clean, `master` is up to date with `origin` and CI passed on its last
   commit. Check that `git config commit.gpgsign` is `true` in this clone.
2. Preview the version: `uvx --from commitizen==4.20.1 cz bump --dry-run`. Commitizen picks it from
   the commit subjects since the last tag: a breaking change bumps major, `feat` minor, `fix`,
   `perf` and `refactor` patch. It refuses a release of other types alone, such as dependency
   updates; add `--increment PATCH` to release them.
3. Run the same command without `--dry-run`. It sets the version, commits `chore: release X.Y.Z`
   with every uncommitted change to a tracked file, and signs the tag `vX.Y.Z`.
4. Push both: `git push --atomic --follow-tags origin master`.

The tag is signed with the maintainer's key, so an agent stops after step 2 and hands over the
commands of steps 3 and 4.

A ruleset on GitHub rejects unsigned commits on `master`. If step 4 fails for that reason,
nothing was pushed: run `git tag -d vX.Y.Z`, `git reset --hard HEAD~1` and
`git config commit.gpgsign true`, then repeat step 3.

The release workflow checks the tag against the version, builds the exe and installer and
publishes the release with the notes from `scripts/release-notes.py`; a tag with `-` is a
pre-release.

## Dependencies

Renovate (`.github/renovate.json`) opens one pull request a week that updates `Cargo.lock` to the
newest compatible versions, security fixes included, and merges it once its checks pass.
Requirements in `Cargo.toml` are raised by hand. To get that pull request before Monday, tick
it under "Awaiting Schedule" in the Dependency Dashboard issue that Renovate keeps.

## Pull requests

One heading, one list, nothing else:

```markdown
## Summary

- add razer viper v3 pro to the device catalog
- keep showing the last battery level while the mouse sleeps
```

Bullets are lowercase, imperative, one line each, and describe behaviour rather than files.

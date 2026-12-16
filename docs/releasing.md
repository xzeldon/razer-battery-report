# Releasing

Both crates share one version, `[workspace.package] version` in the root `Cargo.toml`. Releases
are made straight on `master`, without a pull request, with Commitizen (`.cz.toml`):

1. Check that the tree is clean, `master` is up to date with `origin` and CI passed on its last
   commit.
2. Preview the version: `uvx --from commitizen==4.20.1 cz bump --dry-run`. Commitizen picks it from
   the commit subjects since the last tag: a breaking change bumps major, `feat` minor, `fix`,
   `perf` and `refactor` patch. It refuses a release of other types alone, such as dependency
   updates; add `--increment PATCH` to release them.
3. Run the same command without `--dry-run`. It sets the version, commits `chore: release X.Y.Z`
   with every uncommitted change to a tracked file, and signs the tag `vX.Y.Z`.
4. Push both: `git push --atomic --follow-tags origin master`.

The tag is signed with the maintainer's key, so an agent stops after step 2 and hands over the
commands of steps 3 and 4.

The release workflow checks the tag against the version, builds the exe and installer and
publishes the release with the notes from `scripts/release-notes.py`; a tag with `-` is a
pre-release.

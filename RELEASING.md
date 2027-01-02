# Releasing

How a release is cut and reaches the APT repository.  What the package
holds and how to install it: `README.md`, "Install".


## Versions

One version, the top `Cargo.toml`'s (`[workspace.package]`), names the Debian package `cnsclockii` and
`cnsclockii --version`, which `build.rs` stamps.

- **Release.**  `x.y.z`, built from a clean tree standing exactly on
  the tag `vx.y.z`, with `Cargo.toml` naming `x.y.z`.  `make deb` and
  `release.yml` package it as `x.y.z-1`, cargo-deb's revision when
  none is set.
- **Snapshot.**  Any other build:
  `x.y.z-0~git<commits>.g<commit>[+dirty]`.  Different code never
  shares a version, since dpkg treats reinstalling one as a no-op; the
  `~` sorts it below `x.y.z-1`, so a local build never outranks the
  release apt offers.
- **The next patch, at once.**  The release is followed by "Open
  x.y.(z+1) for development", so a later snapshot sorts above the
  release.  Between releases `Cargo.toml` names the version being
  prepared; `make release` reads it from there.

The version in `Cargo.toml` and the newest entry of
`packaging/debian/changelog` move in one commit.


## Cutting a release

`main` changes only through a pull request, merged by rebase.  A
rebase merge gives each commit a new id, so the tag is made after the
merge, on `main`'s own "Release x.y.z" commit.

The tag's build audits the dependencies against the RustSec advisory
database; an advisory against a locked crate blocks the release.
`make release` and `make release-tag` run `cargo audit` first, so
cargo-audit must be installed (`cargo install cargo-audit --locked`).

1. Branch from the current `main` and run `make release`.  Write the
   changelog entry when it opens `$EDITOR`: newest first, one bullet
   per change a user sees, continuation lines indented four spaces.
   If the newest entry already names x.y.z, it is kept and dated now.
   It commits "Release x.y.z" and "Open x.y.(z+1) for development".

       git fetch origin
       git switch -c release-x.y.z origin/main
       make release

2. Check the release page's notes: `make release-notes`.

3. Push the branch, open a pull request with both commits, and merge
   it by rebase.

4. Tag `main`'s "Release x.y.z" commit and push the tag:

       make release-tag

   It refuses unless exactly one commit on `origin/main` is "Release
   x.y.z", `vx.y.z` exists neither locally nor on `origin`, that
   commit's `Cargo.toml` and changelog name x.y.z, and `cargo audit`
   passes on its `Cargo.lock` (`packaging/release-tag.sh`; `make
   test-release-tag` checks its refusals, and `release.yml` runs it).

Pushing `vx.y.z` runs `.github/workflows/release.yml`: deb-workflows'
`rust-build-deb.yml` builds and tests the package for amd64 and arm64,
audits, and creates the GitHub release with both `.deb`s; then the
notes are set from the changelog and the APT repository's rebuild is
started.  On a push to `main` or a pull request it only builds.


## The APT repository

charlieh0tel/apt-repo (its `README.md`, "Adding a source repo"):

- This repository must be public: apt-repo fetches each source
  repository's latest release with its own `GITHUB_TOKEN`, which cannot
  read a private repository.
- After the first release, a line in apt-repo's `packages.tsv`:
  `charlieh0tel/cnsclockii`, `cnsclockii`, a description, tab-separated;
  then its `./update-packages.sh`.
- The `APT_REPO_TOKEN` secret here, set by apt-repo's
  `set-apt-repo-token.sh`, which sets it on every repository in
  `packages.tsv`.  Without it, `trigger-apt-repo` fails and the daily
  cron picks the release up.

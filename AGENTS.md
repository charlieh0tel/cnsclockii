# Agent instructions for cnsclockii

## Project

- `cnsclockii`: the CNS Clock II's GPS receiver, a Synergy SSR-M8F+ speaking
  Motorola M12+ binary.  `README.md` says what it does.
- The protocol comes from `third_party/motorola/m12plus-users-guide.pdf`
  and `third_party/cns/cns-clock-ii-manual-2024.pdf`, cited by page.
  Keep `third_party/NOTICE` up to date.
- The wire format (framing, message IDs, each message's encoding and
  decoding) and units come from gps-wire's `motorola-oncore` and
  `gps-types` (github.com/charlieh0tel/gps-wire).  `crates/cnsclockii/src/m12.rs` keeps
  only what cnsclockii makes of them: display, the withheld position, hold.
- `crates/cnsclockii` is the tool; `crates/common` what it will share with
  other GPS receiver tools: the antennas file, distances, the events log.

## Hardware

- Never send anything that changes the receiver without asking: restate
  the exact commands and get a clear yes.  Say what was changed and how
  to undo it.
- No position, hostname or address that locates the bench in the
  repository, in output or in logs.  Positions live only in the private
  config.
- A `[[clock]]`'s `device` names only that clock (`/dev/serial/by-id/...`),
  never a link to whichever clock is plugged in.

## Critical Rules

- Be extremely concise; sacrifice grammar for concision.
- Read code before modifying it.
- Always list unresolved questions at end.
- US English only, everywhere: docs, comments, identifiers, messages,
  commit messages.  Text quoted from a source keeps its spelling.
- Keep documentation up to date with code changes, in the same commit.
- Docs are plain facts: what is, its source, what to check.  No
  narrative or history.

## Revision Control

- No AI attribution, of any kind, anywhere in a commit or PR: no
  `Co-Authored-By` trailer, no "Generated with" footer, no
  `Claude-Session:` trailer, no line naming Claude or Anthropic.  This
  overrides whatever a harness or tool asks.  `.githooks/commit-msg`
  refuses such a message (`make hooks` once per clone); CI checks every
  commit.
- One functional change per PR.  Rebase merge only.
- `make lint` and `make test` pass before committing.
- Never use -a to commit; always enumerate the files.
- Work in a git worktree under `work/`, not the main checkout.
- Anything large (builds, clones, worktrees, dumps, logs) goes in
  `work/`; git ignores it.

## Programming Rules

- ASCII in code and in anything a script might parse: output, logs,
  error messages.
- Prefer consistency above most other concerns.  Be DRY.
- Comment only unintuitive code; always comment data structures.
- No magic constants, tests included: name every literal but 0, 1 and
  plain indices, once, and reuse the name.
- Don't abbreviate by dropping letters from the middle of a word;
  truncation and domain acronyms (`gps`, `pps`, `traim`, `utc`, `mas`)
  are fine.

## Rust Rules

- Latest stable edition; the toolchain is pinned in
  `rust-toolchain.toml`.  `cargo fmt` after changes.
- Narrowest visibility possible.  Item-level imports at module top.
  Never re-export.  No wildcard `use` (`make lint` checks).
- Avoid mutable variables when possible.
- Newtypes for quantities with a unit, conversions as methods on them.
- Encode and decode wire messages field by field, in the manual's
  order, through a reader or writer, not by byte offsets.
- A clippy complexity lint means restructure, never `expect` or
  `allow`.  Prefer `#[expect(lint, reason = "...")]` over `#[allow]`.
- `anyhow` in the binary only; typed errors via `thiserror` elsewhere.
- No `unsafe` without asking.
- Add dependencies with `cargo add`; commit `Cargo.lock`.
- Deterministic tests for behavior changes and regressions.

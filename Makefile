# `make lint` and `make test` before each commit (AGENTS.md); CI runs both.
.PHONY: all lint test hooks deb release release-tag test-release-tag release-notes

# Where cargo puts its output, as cargo reads it from the environment.
CARGO_TARGET_DIR ?= target

all: lint test

lint:
	cargo fmt --check
	@# No wildcard imports, `use super::*` in tests included (AGENTS.md):
	@# clippy's wildcard_imports does not report these.
	@if git grep -nE '^\s*(pub(\([a-z]+\))? )?use [^;]*::\*;' -- '*.rs'; then \
		echo "wildcard imports (above)"; exit 1; fi
	cargo clippy --all-targets -- -D warnings

test:
	cargo test

# Once per clone: .githooks/commit-msg refuses a message crediting an AI assistant.
hooks:
	git config core.hooksPath .githooks

# The package's version is the binary's --version, which build.rs
# stamps (RELEASING.md, "Versions"): a snapshot's own, or on a release
# tag cargo-deb's x.y.z-1.  -q prints only the package's path.  Needs
# cargo-deb: cargo install cargo-deb --version 3.8.0 --locked
deb:
	cargo build --release
	@v=$$($(CARGO_TARGET_DIR)/release/cnsclockii --version | awk '{print $$2}'); \
	case "$$v" in \
	  *~git*) cargo deb -p cnsclockii --no-build -q --deb-version "$$v" ;; \
	  *)      cargo deb -p cnsclockii --no-build -q ;; \
	esac

# Make a release's two commits (RELEASING.md, "Cutting a release").
# Refuses a dirty tree, a version already tagged, and a Cargo.lock with
# an advisory, which the tag's build would refuse after the merge.
CARGO_VERSION = $(shell sed -n '0,/^version = "\(.*\)"/s//\1/p' Cargo.toml)
VERSION ?= $(CARGO_VERSION)
# The version development continues on once VERSION is released.
NEXT_VERSION = $(shell echo "$(VERSION)" | awk -F. '{printf "%d.%d.%d", $$1, $$2, $$3 + 1}')
CHANGELOG := packaging/debian/changelog
MAINTAINER := Christopher Hoover <ch@murgatroid.com>
# The changelog's first line for VERSION.
CHANGELOG_ENTRY = cnsclockii ($(VERSION)-1) unstable; urgency=low

release:
	@test -n "$(VERSION)" || { echo "cannot read a version from Cargo.toml" >&2; exit 2; }
	@echo "$(VERSION)" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$$' || \
	    { echo "VERSION must be x.y.z, not $(VERSION)" >&2; exit 2; }
	@test "$(VERSION)" = "$(CARGO_VERSION)" || \
	    { echo "VERSION $(VERSION) is not the $(CARGO_VERSION) in Cargo.toml" >&2; exit 2; }
	@echo "releasing $(VERSION), the version Cargo.toml already names"
	@test -z "$$(git status --porcelain)" || { echo "the tree is dirty" >&2; exit 2; }
	@git rev-parse -q --verify "refs/tags/v$(VERSION)" >/dev/null && \
	    { echo "v$(VERSION) already exists" >&2; exit 2; } || true
	@cargo audit --version >/dev/null 2>&1 || \
	    { echo "make release audits Cargo.lock and needs cargo-audit: cargo install cargo-audit --locked" >&2; exit 2; }
	cargo audit
# A new entry, unless the newest already names VERSION: then its date
# is set to now.
	@if [ "$$(head -1 $(CHANGELOG))" = "$(CHANGELOG_ENTRY)" ]; then \
	  sed -i "0,/^ -- .*/s// -- $(MAINTAINER)  $$(date -R)/" $(CHANGELOG); \
	else \
	  printf '%s\n\n  * \n\n -- %s  %s\n\n%s\n' '$(CHANGELOG_ENTRY)' \
	      '$(MAINTAINER)' "$$(date -R)" "$$(cat $(CHANGELOG))" > $(CHANGELOG).new && \
	  mv $(CHANGELOG).new $(CHANGELOG); \
	fi
	$$EDITOR $(CHANGELOG)
	cargo build
	git add Cargo.toml Cargo.lock $(CHANGELOG)
	git commit -m "Release $(VERSION)"
# Open the next patch version at once (RELEASING.md, "Versions").
	sed -i '0,/^version = ".*"/s//version = "$(NEXT_VERSION)"/' Cargo.toml
	cargo build
	git add Cargo.toml Cargo.lock
	git commit -m "Open $(NEXT_VERSION) for development"
	@echo
	@echo "Committed Release $(VERSION) and Open $(NEXT_VERSION) for development."
	@echo "Open a pull request with both; once it is merged, tag main's"
	@echo "Release $(VERSION) commit with make release-tag"
	@echo "(RELEASING.md, \"Cutting a release\")."

# Tag main's merged "Release x.y.z" commit and push the tag, after
# checking it (packaging/release-tag.sh).  A VERSION given must be the
# newest entry of origin/main's changelog.
release-tag:
	./packaging/release-tag.sh $(if $(filter command line environment,$(origin VERSION)),'$(VERSION)')

# release-tag.sh's refusals and its push, against throwaway repositories
# and a stand-in cargo audit; release.yml runs it.
test-release-tag:
	./packaging/test-release-tag.sh

# The GitHub release's notes, as release.yml sets them from the newest
# changelog entry.
release-notes:
	@./packaging/release-notes.sh

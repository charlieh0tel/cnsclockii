# `make lint` and `make test` before each commit (AGENTS.md); CI runs both.
.PHONY: all lint test hooks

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

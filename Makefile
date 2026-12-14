BIN := target/release/tmux-agent-sidebar
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)

# e.g. make test ARGS=run_with_timeout
ARGS ?=
part ?=

.DEFAULT_GOAL := build
.PHONY: build test test-ignored test-servers clippy lint-shell fmt fmt-check ci check insta-accept bump tag install clean

build: ## Build the release binary tmux loads (strip + lto)
	cargo build --release

test: ## Run the full test suite (pass ARGS="" to filter, e.g. make test ARGS=run_with_timeout)
	cargo test $(ARGS)

clippy: ## Lint with CI's enforcement flags
	cargo clippy --all-targets -- -D warnings

lint-shell: ## Shellcheck the shell layer (same command CI runs)
	shellcheck --severity=style hook.sh install-wizard.sh shell-exit.sh tmux-agent-sidebar.tmux scripts/build-assets.sh fixtures/scenarios/common/_lib.sh
	scripts/lint-test-isolation.sh

test-ignored: ## Run the #[ignore]d tmux integration tests (need a local tmux; isolated via TMUX_TMPDIR)
	# `env -u` keeps TMUX/TMUX_PANE out of the whole test process tree:
	# fixtures ran their scoped kills via ambient env resolution, and a
	# `make test-ignored` from inside tmux (TMUX set) could therefore
	# reach the live server (2026-12-13). The fixtures now kill via
	# explicit `-S <socket>` too — this is the second belt on the same
	# brace.
	env -u TMUX -u TMUX_PANE cargo test -- --ignored --test-threads=1

test-servers: ## List (default) or clean up leaked test tmux servers: make test-servers [kill <pid>...]
	@scripts/tmux-test-servers $(filter-out $@,$(MAKECMDGOALS))

fmt: ## Auto-format all source (run first, before fmt-check)
	cargo fmt

fmt-check: ## Verify formatting only (what CI runs)
	cargo fmt --check

ci: fmt-check clippy test lint-shell test-ignored ## Run everything CI runs (website build is CI-only: `cd website && npm ci && npm run build`)

check: ci ## Alias for ci — run all CI checks locally

insta-accept: ## Accept UI snapshot changes after intentional UI edits
	cargo insta accept

bump: ## Bump the version: make bump part=patch|minor|major (Cargo.toml + plugin.json + Cargo.lock)
	@test -n "$(part)" || { echo "usage: make bump part=patch|minor|major"; exit 1; }
	@case "$(part)" in patch|minor|major) ;; *) echo "invalid part '$(part)' (want patch, minor, or major)"; exit 1;; esac
	@old=$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml); \
	new=$$(awk -v v="$$old" -v part="$(part)" 'BEGIN { \
		split(v, a, "."); \
		if (part == "major")      { a[1]++; a[2] = 0; a[3] = 0 } \
		else if (part == "minor") { a[2]++; a[3] = 0 } \
		else                      { a[3]++ } \
		print a[1] "." a[2] "." a[3] }'); \
	sed -i.bak 's/^version = ".*"/version = "'"$$new"'"/' Cargo.toml && rm -f Cargo.toml.bak; \
	sed -i.bak 's/"version": ".*"/"version": "'"$$new"'"/' .claude-plugin/plugin.json && rm -f .claude-plugin/plugin.json.bak; \
	cargo check --quiet; \
	toml_v=$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml); \
	json_v=$$(sed -n 's/.*"version": "\(.*\)".*/\1/p' .claude-plugin/plugin.json); \
	if [ "$$toml_v" != "$$json_v" ] || [ "$$toml_v" != "$$new" ]; then \
		echo "version drift: Cargo.toml=$$toml_v plugin.json=$$json_v expected=$$new"; exit 1; \
	fi; \
	echo "$$old -> $$new (run make ci, then commit)"

tag: ## Create the vX.Y.Z git tag from the Cargo.toml version (commit the bump first)
	git tag v$(VERSION)
	@echo "tagged v$(VERSION) — push with: git push && git push origin v$(VERSION)"

install: ## Build + copy into bin/, fix up (macOS re-sign), kill running instances, reload tmux.conf
	./install-wizard.sh build-from-source

clean: ## Remove build artifacts
	cargo clean

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "%-14s %s\n", $$1, $$2}'

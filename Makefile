# ANSI color codes
GREEN=\033[0;32m
YELLOW=\033[0;33m
RED=\033[0;31m
BLUE=\033[0;34m
RESET=\033[0m

PROJECT_ROOT=.

.DEFAULT_GOAL := help

########################################################
# Help
########################################################

### Help
.PHONY: help
help: ## Show this help message
	@echo "$(BLUE)Available Make Targets$(RESET)"
	@echo ""
	@awk 'BEGIN {FS = ":.*?## "; category=""} \
		/^### / {category = substr($0, 5); next} \
		/^[a-zA-Z_-]+:.*?## / { \
			if (category != last_category) { \
				if (last_category != "") print ""; \
				print "$(GREEN)" category ":$(RESET)"; \
				last_category = category; \
			} \
			printf "  $(YELLOW)%-23s$(RESET) %s\n", $1, $2 \
		}' $(MAKEFILE_LIST)

########################################################
# App (server + CLI)
########################################################

### App
.PHONY: run build build-release dev build_apps test_apps test_mcp_client_e2e test_mcp_client_e2e_py gen_tool_docs tool_surface_docs_check

run: ## Run the HTTP API server (appctl serve)
	cargo run -p appctl -- serve

build: ## Build the whole workspace (debug)
	cargo build --workspace

build-release: ## Build the whole workspace (release)
	cargo build --workspace --release

dev: ## Run the optional frontend in development mode
	bun run dev

docs: ## Run docs with bun
	@echo "$(GREEN)📚Running docs...$(RESET)"
	@cd docs && bun run dev
	@echo "$(GREEN)✅ Docs run completed.$(RESET)"


########################################################
# Initialization
########################################################

### Initialization
.PHONY: setup init new banner logo

setup: ## Set up dev environment from scratch (installs deps, copies .env, checks tooling)
	@echo "$(BLUE)🔧 Setting up dev environment...$(RESET)"
	@if ! command -v rustup > /dev/null 2>&1; then \
		echo "$(RED)Error: rustup not found. Install from https://rustup.rs$(RESET)"; exit 1; \
	fi
	@rustup show > /dev/null 2>&1
	@echo "$(GREEN)✅ Rust toolchain ready$(RESET)"
	@if ! command -v bun > /dev/null 2>&1; then \
		echo "$(RED)Error: bun not found. Install from https://bun.sh$(RESET)"; exit 1; \
	fi
	@bun install
	@echo "$(GREEN)✅ Node dependencies installed$(RESET)"
	@if [ ! -f .env ]; then \
		cp .env.example .env; \
		echo "$(YELLOW)⚠️  Copied .env.example → .env (fill in API keys before running)$(RESET)"; \
	else \
		echo "$(GREEN)✅ .env already exists$(RESET)"; \
	fi
	@echo "$(GREEN)✅ Setup complete. Run 'make run' to start the server.$(RESET)"

init: ## Onboard the template into a real project (appctl init). Bare = wizard; PROFILE=/CONFIG=/DRY_RUN=1/ARGS= for headless.
	@cargo run -q -p appctl -- init \
		$(if $(PROFILE),--profile $(PROFILE),) \
		$(if $(CONFIG),--config $(CONFIG),) \
		$(if $(DRY_RUN),--dry-run,) \
		$(ARGS)

new: ## Scaffold a new engine command (usage: make new name=fetch_url [description="..."])
	@if [ -z "$(name)" ]; then \
		echo "$(RED)Error: 'name' is required$(RESET)"; \
		echo "Usage: make new name=<command_name> [description=\"...\"]"; \
		exit 1; \
	fi
	@cargo run -q -p appctl -- new $(name) $(if $(description),--description "$(description)",)

### Asset Generation
.PHONY: banner logo

banner: ## Generate project banner image (requires APP__GEMINI_API_KEY)
	@echo "$(YELLOW)🔍Generating banner...$(RESET)"
	@cargo run -p assetgen --bin asset-gen -- banner
	@echo "$(GREEN)✅Banner generated at media/banner.png$(RESET)"

logo: ## Generate logo, icons, and favicon (requires APP__GEMINI_API_KEY)
	@echo "$(YELLOW)🔍Generating logo and favicon...$(RESET)"
	@cargo run -p assetgen --bin asset-gen -- logo
	@echo "$(GREEN)✅Logo assets saved to docs/public/$(RESET)"



########################################################
# Run Tests
########################################################

### Testing
test: ## Run Rust tests
	@echo "$(GREEN)🧪Running Rust Tests...$(RESET)"
	cargo test --workspace
	@echo "$(GREEN)✅Rust Tests Passed.$(RESET)"

# Same credentials as the CI Postgres service (.github/workflows/rust_checks.yaml).
TEST_DATABASE_URL ?= postgres://postgres:postgres@127.0.0.1:5432/apptest

.PHONY: test_postgres

# Exported, not interpolated into the recipe: a URL with `&` options stays one
# value, and the URL (which may hold a password) is never echoed.
test_postgres: export TEST_DATABASE_URL := $(TEST_DATABASE_URL)
test_postgres: ## Run the Rust tests on Postgres (each Db::in_memory() gets a fresh schema; TEST_DATABASE_URL=...)
	@echo "$(GREEN)🧪Running Rust Tests on Postgres (TEST_DATABASE_URL)...$(RESET)"
	@cargo test --workspace
	@echo "$(GREEN)✅Postgres Rust Tests Passed.$(RESET)"

# Tiers are cargo-nextest profiles; see .config/nextest.toml for how a test is
# classified (a `slow_` / `nondeterministic_` name prefix, or a listed filter).
NEXTEST := cargo nextest run --workspace --no-tests=warn

.PHONY: check_nextest test_fast test_slow test_nondeterministic test_flaky
check_nextest:
	@command -v cargo-nextest > /dev/null 2>&1 || { \
		echo "$(RED)Error: cargo-nextest not found. Install: cargo install cargo-nextest --locked$(RESET)"; \
		exit 1; }

test_fast: check_nextest ## Run fast tests (exclude slow/nondeterministic; nextest)
	@echo "$(GREEN)🧪Running Fast Rust Tests...$(RESET)"
	$(NEXTEST) --profile fast
	@echo "$(GREEN)✅Fast Rust Tests Passed.$(RESET)"

APPS := $(patsubst %/package.json,%,$(wildcard crates/mcp/apps/*/package.json))

build_apps: ## Rebuild every MCP App bundle (crates/mcp/apps/*/dist, committed)
	@for d in $(APPS); do echo "$(YELLOW)📦 $$d$(RESET)"; (cd $$d && bun install --frozen-lockfile && bun run build) || exit 1; done

test_apps: ## Type-check and test every MCP App frontend
	@for d in $(APPS); do echo "$(YELLOW)🧪 $$d$(RESET)"; (cd $$d && bun install --frozen-lockfile && bun run test) || exit 1; done

CLIENT_E2E := crates/mcp/client_e2e

test_mcp_client_e2e: ## Drive /mcp with the official MCP TypeScript client: 2026-07-28 elicitation rounds + a 2025-11-25 session (builds appctl; NOT in make ci)
	@echo "$(YELLOW)🧪 MCP client e2e ($(CLIENT_E2E))...$(RESET)"
	cd $(CLIENT_E2E) && bun install --frozen-lockfile && bun run e2e

CLIENT_E2E_PY := crates/mcp/client_e2e_py

test_mcp_client_e2e_py: ## Same rounds with the official MCP Python SDK (uv, PEP 723 script + lockfile; builds appctl; NOT in make ci)
	@echo "$(YELLOW)🧪 MCP client e2e ($(CLIENT_E2E_PY))...$(RESET)"
	cd $(CLIENT_E2E_PY) && uv run --locked mrtr.py

gen_tool_docs: ## Regenerate the MCP tool reference (docs/content/docs/tools.mdx) from the registry
	UPDATE_TOOL_DOCS=1 cargo test -q -p app-mcp --test tool_docs

tool_surface_docs_check: ## Fail if the MCP tool reference has drifted from the registry
	cargo test -q -p app-mcp --test tool_docs

test_slow: check_nextest ## Run slow tests only (nextest)
	@echo "$(GREEN)🧪Running Slow Rust Tests...$(RESET)"
	$(NEXTEST) --profile slow
	@echo "$(GREEN)✅Slow Rust Tests Passed.$(RESET)"

test_nondeterministic: check_nextest ## Run nondeterministic tests only (nextest)
	@echo "$(GREEN)🧪Running Nondeterministic Rust Tests...$(RESET)"
	$(NEXTEST) --profile nondeterministic
	@echo "$(GREEN)✅Nondeterministic Rust Tests Passed.$(RESET)"

FLAKY_RUNS ?= 3

test_flaky: check_nextest ## Repeat fast tests to detect flaky tests (FLAKY_RUNS=3; nextest)
	@echo "$(GREEN)🧪Running Flaky Test Detection ($(FLAKY_RUNS) runs)...$(RESET)"
	@case "$(FLAKY_RUNS)" in \
		''|*[!0-9]*|0) echo "$(RED)Error: FLAKY_RUNS must be a positive integer$(RESET)"; exit 1;; \
	esac
	@for i in $$(seq $(FLAKY_RUNS)); do \
		echo "Run $$i..."; \
		$(NEXTEST) --profile fast --retries 0 || exit 1; \
	done
	@echo "$(GREEN)✅Flaky Test Detection Passed.$(RESET)"


########################################################
# Code Quality
########################################################

### Code Quality
.PHONY: fmt lint knip audit link-check file_len_check import_lint check_ai_writing sync-agent-config lint_immutable_refs ci

# Pinned (keep equal to package.json): a bare `bunx @biomejs/biome` fetches the
# latest release when node_modules is absent, and newer rules reformat files.
BIOME := bunx @biomejs/biome@2.4.5

fmt: ## Format code with Biome and rustfmt
	@echo "$(YELLOW)✨ Formatting and linting with Biome...$(RESET)"
	$(BIOME) check --write --unsafe .
	@echo "$(YELLOW)✨ Formatting Rust code...$(RESET)"
	cargo fmt --all
	@echo "$(GREEN)✅ Formatting completed.$(RESET)"

lint: ## Lint code with Biome and Clippy
	@echo "$(YELLOW)🔍 Checking with Biome...$(RESET)"
	$(BIOME) check .
	@echo "$(YELLOW)🔍 Linting Rust code with Clippy...$(RESET)"
	cargo clippy --workspace --all-targets -- -D warnings
	@echo "$(GREEN)✅ Linting completed.$(RESET)"

knip: ## Find unused files, dependencies, and exports
	@echo "$(YELLOW)🔍 Running Knip...$(RESET)"
	@bun install --force >/dev/null 2>&1 || true
	bun run knip
	@echo "$(GREEN)✅ Knip completed.$(RESET)"

audit: ## Audit dependencies for vulnerabilities
	@echo "$(YELLOW)🔍 Auditing frontend dependencies...$(RESET)"
	bun audit  # root lockfile also covers the docs workspace
	@for d in $(APPS) $(CLIENT_E2E); do echo "$(YELLOW)🔍 $$d$(RESET)"; (cd $$d && bun audit) || exit 1; done
	@echo "$(YELLOW)🔍 $(CLIENT_E2E_PY) (PyPI advisories)$(RESET)"
	@if command -v uv > /dev/null 2>&1; then \
		req=$$(mktemp) && trap 'rm -f "$$req"' EXIT && \
		(cd $(CLIENT_E2E_PY) && uv export -q --script mrtr.py --locked --format requirements.txt) > "$$req" \
			|| { echo "$(RED)uv export failed: is mrtr.py.lock stale?$(RESET)"; exit 1; }; \
		uvx -q pip-audit@2.10.1 --disable-pip -r "$$req" || exit 1; \
	else \
		echo "$(YELLOW)⚠️ uv not installed. Skipping the Python e2e client audit.$(RESET)"; \
	fi
	@echo "$(YELLOW)🔍 Auditing Rust dependencies...$(RESET)"
	@if command -v cargo-deny > /dev/null 2>&1; then \
		cargo deny check; \
	else \
		echo "$(YELLOW)⚠️ cargo-deny not installed. Skipping Rust audit.$(RESET)"; \
	fi
	@echo "$(GREEN)✅ Audit completed.$(RESET)"

link-check: ## Check for broken links in markdown files
	@echo "$(YELLOW)🔍 Checking links...$(RESET)"
	@if command -v lychee > /dev/null 2>&1; then \
		lychee .; \
	else \
		echo "$(YELLOW)⚠️ lychee not installed. Falling back to docs lint script...$(RESET)"; \
		cd docs && bun run lint:links; \
	fi
	@echo "$(GREEN)✅ Link check completed.$(RESET)"

file_len_check: ## Check TS/RS files don't exceed max line count
	@echo "$(YELLOW)🔍 Checking file lengths...$(RESET)"
	@bun run scripts/check_file_length.ts
	@echo "$(GREEN)✅ File length check completed.$(RESET)"

import_lint: ## Enforce crate boundaries (engine core must not depend on transport crates)
	@echo "$(YELLOW)🔍 Checking crate import boundaries...$(RESET)"
	@bun run scripts/check_import_boundaries.ts
	@echo "$(GREEN)✅ Crate boundary check completed.$(RESET)"

check_ai_writing: ## Check for AI-writing tells (em dashes)
	@echo "$(YELLOW)🔍 Checking AI writing patterns...$(RESET)"
	@bun run scripts/check_ai_writing.ts
	@echo "$(GREEN)✅ AI writing check completed.$(RESET)"

sync-agent-config: ## Sync Claude <-> Codex skills, subagents & AGENTS.md mirrors
	@echo "$(YELLOW)🔁 Syncing Claude <-> Codex agent config...$(RESET)"
	@bun run scripts/sync_agent_config.ts
	@echo "$(GREEN)✅ Agent config synced.$(RESET)"

.PHONY: sync-agent-config-check
sync-agent-config-check: ## Fail if Claude <-> Codex config is out of sync (drift gate)
	@echo "$(YELLOW)🔍 Checking Claude <-> Codex config sync...$(RESET)"
	@bun run scripts/sync_agent_config.ts --check
	@echo "$(GREEN)✅ Agent config in sync.$(RESET)"

lint_immutable_refs: ## Fail if a Dockerfile or GitHub Actions file uses a mutable image tag or action ref
	@echo "$(YELLOW)🔍 Checking for mutable image/action references...$(RESET)"
	@python3 scripts/check_immutable_refs.py
	@echo "$(GREEN)✅ All non-exempt references are pinned.$(RESET)"

ci: fmt lint knip audit link-check test file_len_check import_lint check_ai_writing sync-agent-config-check lint_immutable_refs ## Run all CI checks
	@echo "$(GREEN)✅ CI checks completed.$(RESET)"


########################################################
# Release
########################################################

### Release
.PHONY: bump-version
bump-version: ## Bump version across all manifests (usage: make bump-version VERSION=x.y.z)
	@if [ -z "$(VERSION)" ]; then \
		echo "$(RED)Error: VERSION is required$(RESET)"; \
		echo "Usage: make bump-version VERSION=x.y.z"; \
		exit 1; \
	fi
	@for f in crates/cli/Cargo.toml crates/engine/Cargo.toml crates/config/Cargo.toml crates/assetgen/Cargo.toml; do \
		perl -i.bak -0pe 's/^version = "[^"]*"/version = "$(VERSION)"/m' $$f && rm $$f.bak; \
	done
	@jq --arg v "$(VERSION)" '.version = $$v' package.json > /tmp/_package.json && mv /tmp/_package.json package.json
	@cargo update --workspace
	@echo "$(GREEN)✅ Version bumped to $(VERSION) across all crate manifests and package.json$(RESET)"
	@echo "$(YELLOW)Next steps (cargo-dist cuts the release from the tag):$(RESET)"
	@echo "  git add crates/*/Cargo.toml package.json Cargo.lock"
	@echo "  git commit -m '⚙️ bump version to $(VERSION)'"
	@echo "  git tag v$(VERSION)"
	@echo "  git push origin main --tags"


########################################################
# MCP App e2e in a real host (opt-in, NOT in make ci)
########################################################

### MCP App e2e
APPS_E2E := .agents/skills/chatgpt-app-e2e/scripts
.PHONY: test_apps_e2e
test_apps_e2e: ## Drive the real ChatGPT desktop app against appctl serve's /mcp (one-time setup.sh + OPENROUTER_API_KEY; NOT in make ci)
	@bash -c 'source $(APPS_E2E)/lib.sh && test -x "$$CHATGPT_BIN"' || { \
		echo "$(YELLOW)⚠️  ChatGPT app not installed yet. Run once: bash $(APPS_E2E)/setup.sh$(RESET)"; \
		echo "$(YELLOW)   (needs persistent.oaistatic.com + openrouter.ai reachable; ~500 MB)$(RESET)"; exit 1; }
	@test -n "$$OPENROUTER_API_KEY" || { echo "$(RED)OPENROUTER_API_KEY is not set (the app's agent runs on OpenRouter)$(RESET)"; exit 1; }
	@echo "$(YELLOW)🤖 Running ChatGPT-app MCP App e2e (real desktop host)...$(RESET)"
	@trap 'bash $(APPS_E2E)/down.sh >/dev/null' EXIT; trap 'exit 130' INT TERM; \
		bash $(APPS_E2E)/up.sh && bash $(APPS_E2E)/run_all.sh; rc=$$?; \
		if [ $$rc -eq 0 ]; then echo "$(GREEN)✅ MCP App e2e passed.$(RESET)"; \
		else echo "$(RED)❌ MCP App e2e failed (see $${E2E_HOME:-$$HOME/chatgpt-e2e}/test_*.out)$(RESET)"; fi; exit $$rc

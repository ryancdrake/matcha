BIN := matcha
SRC := src
TARGET := target/release/$(BIN)
PREFIX := $(HOME)/.matcha

.PHONY: build test test-js check clippy smoke clean install uninstall harness harness-check

build:
	cargo build --release

check:
	cargo check

test: test-js
	cargo test

# Adapter-shape tests (OpenCode plugin). Node's built-in runner — no dependency.
# These guard the transcript shape each harness actually sends; the Rust suite
# can only prove the binary retains a payload it is given, not that an adapter
# ever produces one.
test-js:
	node --test plugins/opencode/

clippy:
	cargo clippy --all-targets -- -D warnings

smoke: build
	@# Isolated from the developer's real db: a temp MATCHA_DB/MATCHA_CONFIG so
	@# the smoke store/page never touch ~/.matcha/matcha.db. provider=none keeps
	@# it fast (no model) — the point is the write/read path, not embeddings.
	@tmp=$$(mktemp -d); \
	printf '[embed]\nprovider = "none"\n' > "$$tmp/config.toml"; \
	MATCHA_DB="$$tmp/matcha.db" MATCHA_CONFIG="$$tmp/config.toml" \
	$(PREFIX)/bin/$(BIN) init && \
	$(PREFIX)/bin/$(BIN) version && \
	$(PREFIX)/bin/$(BIN) store --kind reference --title "smoke entry" --tags smoke "verify" && \
	$(PREFIX)/bin/$(BIN) page >/dev/null; \
	rc=$$?; rm -rf "$$tmp"; exit $$rc

clean:
	cargo clean

# Install the binary + hooks into ~/.matcha (never auto-registered).
# Canonical binary path: ~/.matcha/bin/matcha. Resolution order used by all
# harness adapters (env MATCHA → ~/.matcha/bin/matcha → PATH):
install: build
	mkdir -p $(PREFIX)/bin $(PREFIX)/hooks
	cp $(TARGET) $(PREFIX)/bin/$(BIN)
	cp hooks/*.sh $(PREFIX)/hooks/
	chmod +x $(PREFIX)/hooks/*.sh
	@echo ""
	@echo "installed: $(PREFIX)/bin/$(BIN)"
	@echo "next:      $(PREFIX)/bin/$(BIN) init"
	@echo "note:      the binary is not on PATH; use the full path, or add"
	@echo "           $(PREFIX)/bin to your PATH in your shell rc."

uninstall:
	rm -f $(PREFIX)/bin/$(BIN) $(PREFIX)/hooks/*.sh

# Register matcha with agent harnesses (deliberate, never automatic).
#   make harness <claude|codex|opencode|hermes>   — register one
#   make harness-all                              — register all four
#   make harness-check                            — read-only status (all)
# Per-harness check: ./scripts/harness.sh <name> --check
.PHONY: harness harness-claude harness-codex harness-opencode harness-hermes harness-all harness-check
harness: harness-all

harness-claude:
	./scripts/harness.sh claude

harness-codex:
	./scripts/harness.sh codex

harness-opencode:
	./scripts/harness.sh opencode

harness-hermes:
	./scripts/harness.sh hermes

harness-all:
	./scripts/harness.sh all

harness-check:
	./scripts/harness.sh all --check

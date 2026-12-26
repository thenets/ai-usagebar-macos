PREFIX ?= /usr/local

.PHONY: build install uninstall test smoke clippy fmt clean \
	release-build release-check release-dry-run release-publish screenshots

build:
	cargo build --locked --release

install: build
	install -Dm755 target/release/ai-usagebar     $(DESTDIR)$(PREFIX)/bin/ai-usagebar
	install -Dm755 target/release/ai-usagebar-tui $(DESTDIR)$(PREFIX)/bin/ai-usagebar-tui
	install -Dm644 config.example.toml            $(DESTDIR)$(PREFIX)/share/ai-usagebar/config.example.toml
	install -Dm644 README.md                      $(DESTDIR)$(PREFIX)/share/doc/ai-usagebar/README.md
	install -Dm644 LICENSE                        $(DESTDIR)$(PREFIX)/share/licenses/ai-usagebar/LICENSE

uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/ai-usagebar
	rm -f $(DESTDIR)$(PREFIX)/bin/ai-usagebar-tui
	rm -rf $(DESTDIR)$(PREFIX)/share/ai-usagebar
	rm -rf $(DESTDIR)$(PREFIX)/share/doc/ai-usagebar
	rm -rf $(DESTDIR)$(PREFIX)/share/licenses/ai-usagebar

test:
	cargo test --locked

smoke:
	@echo "Running live API smoke tests (requires creds in shell env)..."
	cargo test --locked --test live -- --ignored --nocapture

clippy:
	cargo clippy --locked --all-targets -- -D warnings

fmt:
	cargo fmt

clean:
	cargo clean

# --- The macOS app on https://dist.thenets.org (docs/release.md) ---
# Publish from the commit the package was built from: the build number is the
# commit count, and both are checked against the package.
RELEASE_VERSION ?= $(shell sed -n 's/^VERSION="\([0-9.]*\)".*/\1/p' macos/bundle.sh)
RELEASE_BUILD   ?= $(shell git rev-list --count HEAD)
RELEASE_DMG      = macos/dist/AIUsageBar-$(RELEASE_VERSION).dmg
DIST            ?= dist
DIST_CHANNEL    ?= beta

release-build:      # needs MACOS_NOTARY_PROFILE
	macos/release.sh "$(RELEASE_VERSION)" "$(RELEASE_BUILD)"

release-check:
	macos/check-release.sh "$(RELEASE_DMG)" "$(RELEASE_VERSION)" "$(RELEASE_BUILD)"

release-dry-run:
	$(MAKE) --no-print-directory release-publish DIST_FLAGS="--dry-run $(DIST_FLAGS)"

release-publish: release-check
	$(DIST) publish --app-config dist.toml --version "$(RELEASE_VERSION)" --build "$(RELEASE_BUILD)" \
		--channel "$(DIST_CHANNEL)" --commit "$$(git rev-parse HEAD)" $(DIST_FLAGS)

screenshots:        # docs/shots/*.png and docs/icon.png, from demo data
	macos/screenshots/run.sh

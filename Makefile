# rustbeef: build, run, test, install. Run `make` to see the targets.
#
# Packagers: DESTDIR is honoured, e.g. make install DESTDIR=pkg PREFIX=/usr

CARGO   ?= cargo
# Your home folder by default: no sudo needed. System-wide: PREFIX=/usr/local (with sudo).
PREFIX  ?= $(HOME)/.local
DESTDIR ?=
BINDIR  := $(DESTDIR)$(PREFIX)/bin
APPDIR  := $(DESTDIR)$(PREFIX)/share/applications
ICONDIR := $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps
BIN     := target/release/rustbeef

# Under sudo, HOME is root's: the default PREFIX would install into /root/.local.
define not_root_home
	@if [ "$$(id -u)" = 0 ] && [ "$(origin PREFIX)" = file ]; then \
		echo "as root, give PREFIX: sudo make $@ PREFIX=/usr/local (or run make $@ without sudo)"; exit 1; fi
endef

# Tells the desktop about the new menu entry. Packagers do this themselves. An icon cache
# is only updated if there is one: a new one would hide icons added later.
define refresh_menu
	@if [ -z "$(DESTDIR)" ]; then \
		update-desktop-database -q "$(PREFIX)/share/applications" 2>/dev/null || true; \
		if [ -f "$(PREFIX)/share/icons/hicolor/icon-theme.cache" ]; then \
			gtk-update-icon-cache -q -t -f "$(PREFIX)/share/icons/hicolor"; fi; \
		touch "$(PREFIX)/share/icons/hicolor" 2>/dev/null || true; fi
endef

.PHONY: help build release debug run test check lint fmt fixtures screenshots install uninstall clean

# `make` alone only lists the targets.
.DEFAULT_GOAL := help

help:
	@echo "rustbeef $$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
	@echo
	@echo "Build and run:"
	@echo "  make build          release build → $(BIN)"
	@echo "  make run            build and start (make run ARGS=\"~/Music/album\" to play something)"
	@echo "  make debug          debug build (faster to compile, slower to run)"
	@echo
	@echo "Develop:"
	@echo "  make test           all tests"
	@echo "  make lint           formatting check + clippy (warnings are errors)"
	@echo "  make check          lint + test"
	@echo "  make fmt            format the code"
	@echo "  make screenshots    draw the window into target/screenshots, light and dark"
	@echo "  make fixtures       make the audio files for the tests again (needs ffmpeg and metaflac)"
	@echo
	@echo "Install:"
	@echo "  make install        build and install for you, in $(PREFIX) (no sudo needed)"
	@echo "  make uninstall      remove it again (your playlist is kept)"
	@echo "                      system-wide: make build && sudo make install PREFIX=/usr/local"
	@echo
	@echo "Clean up:"
	@echo "  make clean          remove build artifacts"

# Cargo itself skips the work when nothing changed.
build release:
	$(CARGO) build --release --locked

debug:
	$(CARGO) build --locked

# Starts the binary directly, so that cargo does not stay in memory behind it.
run: build
	@$(BIN) $(ARGS)

test:
	@CARGO="$(CARGO)" scripts/test.sh

check: lint test

lint:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets --locked -- -D warnings

fmt:
	$(CARGO) fmt --all

screenshots:
	$(CARGO) test --locked -p rustbeef --features screenshots screenshots
	@ls target/screenshots/*.png

fixtures:
	scripts/make-fixtures.sh

# Builds first, except under sudo: building as root would leave root-owned files in target/.
install:
	$(not_root_home)
	@if [ "$$(id -u)" != 0 ]; then $(MAKE) --no-print-directory build; \
	elif [ ! -x $(BIN) ]; then echo "$(BIN) not found: run 'make build' first, without sudo"; exit 1; fi
	install -Dm755 $(BIN) "$(BINDIR)/rustbeef"
	install -Dm644 crates/rustbeef/data/rustbeef.svg "$(ICONDIR)/rustbeef.svg"
	install -Dm644 crates/rustbeef/data/rustbeef.desktop "$(APPDIR)/rustbeef.desktop"
	sed -i 's|@BIN@|"$(PREFIX)/bin/rustbeef"|' "$(APPDIR)/rustbeef.desktop"
	$(refresh_menu)
	@echo "installed $$($(BIN) --version) to $(PREFIX)"
	@case ":$$PATH:" in *":$(PREFIX)/bin:"*) ;; *) echo "note: $(PREFIX)/bin is not in your PATH; add it to start rustbeef by name";; esac

# Your playlist is kept (~/.local/state/rustbeef).
uninstall:
	$(not_root_home)
	rm -f "$(BINDIR)/rustbeef" "$(ICONDIR)/rustbeef.svg" "$(APPDIR)/rustbeef.desktop"
	$(refresh_menu)
	@echo "removed rustbeef from $(PREFIX) (your playlist is kept)"

clean:
	$(CARGO) clean

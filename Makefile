# Build, check and install disp.
#
#   make           build
#   make test      unit tests and the test.sh acceptance suite
#   make install   build and install to ~/.local/bin/disp
#   make gui           build the graphical shell disp-gui
#   make install-gui   build it and install to ~/.local/bin/disp-gui
#   make tray          build the tray icon disp-tray (Linux, macOS)
#   make install-tray  build it and install to ~/.local/bin/disp-tray
#   make bump      raise the build number: 0.8.001 → 0.8.002

PREFIX ?= $(HOME)/.local
BIN := $(PREFIX)/bin/disp
BUILT := target/release/disp

.PHONY: build test install drain gui install-gui tray install-tray bump

build:
	cargo build --release

test: build
	cargo test --release
	bash test.sh $(BUILT)

# Agent hooks call disp all the time, so the file is replaced by a rename, not
# overwritten: at any moment either the old version or the new one is in place.
install: build
	install -m 755 $(BUILT) $(BIN).new
	mv -f $(BIN).new $(BIN)
	@$(MAKE) --no-print-directory drain
	@$(BIN) --version

# Waits for the hooks that run now. One that was already running when the file was
# replaced goes on with the old version and may write a session record in a way the new
# one does not see coming, so `disp say` could type to an agent that has just begun a
# turn. A hook lives for a few seconds at most.
drain:
	@command -v pgrep >/dev/null || { sleep 5; exit 0; }; \
	left=$$(pgrep -u "$$(id -u)" -f '^([^ ]*/)?disp hook ' | tr '\n' ' '); \
	for _ in $$(seq 100); do \
	  now=$$left; left=; \
	  for pid in $$now; do kill -0 "$$pid" 2>/dev/null && left="$$left $$pid"; done; \
	  [ -z "$$left" ] && exit 0; \
	  sleep 0.1; \
	done; \
	echo "hooks of the previous version still run, processes:$$left" >&2; \
	echo "do not use disp say until they are gone" >&2; \
	exit 1

# The graphical shell is a separate package with heavy dependencies: it takes about two
# minutes to build.
gui:
	cargo build --release -p disp-gui

install-gui: gui
	install -m 755 target/release/disp-gui $(PREFIX)/bin/disp-gui.new
	mv -f $(PREFIX)/bin/disp-gui.new $(PREFIX)/bin/disp-gui
	@$(PREFIX)/bin/disp-gui --help | head -1

# The tray icon is a separate package too: on Linux it talks to the shell over D-Bus,
# on macOS to AppKit. A running icon does not get in the way of replacing the file: the
# old process runs the old version until it is restarted.
tray:
	cargo build --release -p disp-tray

install-tray: tray
	install -m 755 target/release/disp-tray $(PREFIX)/bin/disp-tray.new
	mv -f $(PREFIX)/bin/disp-tray.new $(PREFIX)/bin/disp-tray
	@$(PREFIX)/bin/disp-tray --version

# The build number is the third number of the version in the first `version = "…"` line
# of Cargo.toml (the [workspace.package] section: disp and disp-gui share the version). It
# is raised before every build that goes into use, so that the panel header and
# `disp --version` show that the new one is running.
bump:
	@awk 'BEGIN { FS = OFS = "\"" } \
	     !done && /^version = "/ { split($$2, v, "."); $$2 = v[1] "." v[2] "." v[3] + 1; \
	       printf "сборка %s.%s.%03d\n", v[1], v[2], v[3] + 1 > "/dev/stderr"; done = 1 } \
	     { print }' Cargo.toml > Cargo.toml.new
	@mv Cargo.toml.new Cargo.toml

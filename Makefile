# Build from the repository root.
# Prefer the active rustup toolchain when available, unless explicitly overridden.
ifeq ($(strip $(CARGO)$(RUSTC)),)
RUSTUP_BIN := $(dir $(shell rustup which rustc 2>/dev/null))
ifneq ($(RUSTUP_BIN),)
export PATH := $(RUSTUP_BIN):$(PATH)
endif
endif

CARGO ?= cargo
PYTHON ?= python3
MANIFEST := compiler/Cargo.toml
K2_DIR ?= emulators/wildbitsk2-emu
K2_BIN := $(abspath $(K2_DIR)/target/release/k2emu)

.PHONY: all tools cc8b da8b as8b eightbit-explorer check test test-tools test-c emulator help
.PHONY: clean clean-work clean-build ports FORCE
.PHONY: k2emu k2-firmware k2-run k2-probe test-k2 test-k2-basic
.PHONY: x16 k2 sdl mac windows linux c64

# The default stays small. Explicitly request all to include optional ports.
tools:
	$(CARGO) build --release --manifest-path $(MANIFEST) --bins

all: tools
ifneq ($(wildcard ports/Makefile),)
	$(MAKE) -C ports all
endif

cc8b da8b as8b eightbit-explorer:
	$(CARGO) build --release --manifest-path $(MANIFEST) --bin $@

check:
	$(CARGO) check --manifest-path $(MANIFEST) --all-targets

test: test-tools
	$(CARGO) test --release --manifest-path $(MANIFEST) --all-targets --no-fail-fast

test-tools:
	$(PYTHON) -B skills/port-to-clean/scripts/test_clean.py
	$(PYTHON) -B tools/test_x16_budget.py
	$(PYTHON) -B tools/test_x16_port_budget.py
	$(PYTHON) -B tools/test_install_x16_emulator.py

test-c:
	$(PYTHON) -B tools/test_c_portability.py

emulator:
	$(PYTHON) -B tools/install_x16_emulator.py

$(K2_DIR)/Cargo.toml:
	git clone https://github.com/benjcooley/wildbitsk2-emu.git "$(K2_DIR)"

k2emu: $(K2_DIR)/Cargo.toml
	$(MAKE) -C "$(K2_DIR)" build

k2-firmware: $(K2_DIR)/Cargo.toml
	$(MAKE) -C "$(K2_DIR)" firmware

k2-run: k2emu k2-firmware
	"$(K2_BIN)"

k2-probe: cc8b k2emu
	$(PYTHON) -B tools/k2/examples/probe.py "$(K2_BIN)"

test-k2: k2-probe
	$(MAKE) -C "$(K2_DIR)" test
	CC8B="$(CURDIR)/compiler/target/release/cc8b" $(CARGO) test --release --locked --manifest-path tools/k2/Cargo.toml --test compiler -- --ignored --nocapture
	K2EMU="$(K2_BIN)" $(PYTHON) -B tools/k2/test_pack.py

test-k2-basic: k2emu k2-firmware
	mkdir -p work/k2
	"$(K2_BIN)" --check-basic --png work/k2/boot.png

# Forward named requests to the optional checkout. A delivery directory can
# already exist, so its timestamp never decides whether a port is current.
ports:
	$(MAKE) -C ports help

x16 k2 c64: cc8b

x16 k2 c64 sdl mac windows linux:
	$(MAKE) -C ports $@

# Give each pattern its own rule. Make treats multiple patterns in one
# rule as products of one recipe and can skip a second requested platform.
build/%: FORCE
	$(if $(filter build/sdl/% build/mac/% build/windows/% build/linux/%,$@),,$(MAKE) cc8b)
	$(MAKE) -C ports "$@"

test/%: FORCE
	$(MAKE) -C ports "$@"

FORCE:

# Keep installed tools and the separate emulator and ports checkouts.
clean: clean-work clean-build

clean-work:
	rm -rf ./work

clean-build:
	rm -rf ./build

help:
	@echo "make                         Build the compiler tools in compiler/target/release"
	@echo "make all                     Build the tools and every available port package"
	@echo "make x16 | k2 | c64          Package every port for one platform"
	@echo "make sdl                     Build all three standalone desktop versions"
	@echo "make mac | windows | linux   Build one desktop platform"
	@echo "make ports                   List targets in the optional ports checkout"
	@echo "make build/PLATFORM/PORT     Package one port under build/PLATFORM/"
	@echo "make test/PORT               Run one port's checks under work/"
	@echo "make clean-work              Remove temporary files, captures and test runs"
	@echo "make clean-build             Remove the packaged outputs under build/"
	@echo "make clean                   Remove both directories, including any local saves inside"
	@echo "make cc8b | da8b | as8b | eightbit-explorer   Build one tool"
	@echo "make check                   Type-check all Rust targets"
	@echo "make test                    Run Rust and utility tests"
	@echo "make test-tools              Run the Python utility checks"
	@echo "make emulator                Install the optional X16 emulator"
	@echo "make k2emu                   Build the standalone Rust Wildbits K2 emulator"
	@echo "make k2-run                  Fetch verified firmware and boot the K2"
	@echo "make k2-probe                Build and execute 6502 and 65816 PGZ examples"
	@echo "make test-k2                 Run the firmware-free K2 and 65816 tests"
	@echo "make test-k2-basic           Boot K2 firmware and verify keyboard input"
	@echo "make test-c                  Check C examples and runtime with GCC and Clang"

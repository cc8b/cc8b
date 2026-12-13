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

.PHONY: all cc8b da8b as8b eightbit-explorer check test test-tools test-c emulator help
.PHONY: k2emu k2-firmware k2 k2-probe test-k2 test-k2-basic

all:
	$(CARGO) build --release --manifest-path $(MANIFEST) --bins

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

k2: k2emu k2-firmware
	"$(K2_BIN)"

k2-probe: cc8b k2emu
	$(PYTHON) -B tools/k2/examples/probe.py "$(K2_BIN)"

test-k2: k2-probe
	$(MAKE) -C "$(K2_DIR)" test
	CC8B="$(CURDIR)/compiler/target/release/cc8b" $(CARGO) test --release --locked --manifest-path tools/k2/Cargo.toml --test compiler -- --ignored --nocapture
	K2EMU="$(K2_BIN)" $(PYTHON) -B tools/k2/test_pack.py

test-k2-basic: k2emu k2-firmware
	mkdir -p build/k2
	"$(K2_BIN)" --check-basic --png build/k2/boot.png

help:
	@echo "make                         Build the compiler tools in compiler/target/release"
	@echo "make cc8b | da8b | as8b | eightbit-explorer   Build one tool"
	@echo "make check                   Type-check all Rust targets"
	@echo "make test                    Run Rust and utility tests"
	@echo "make test-tools              Run the Python utility checks"
	@echo "make emulator                Install the optional X16 emulator"
	@echo "make k2emu                   Build the standalone Rust Wildbits K2 emulator"
	@echo "make k2                      Fetch verified firmware and boot the K2"
	@echo "make k2-probe                Build and execute 6502 and 65816 PGZ examples"
	@echo "make test-k2                 Run the firmware-free K2 and 65816 tests"
	@echo "make test-k2-basic           Boot K2 firmware and verify keyboard input"
	@echo "make test-c                  Check C examples and runtime with GCC and Clang"

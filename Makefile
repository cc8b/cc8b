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

.PHONY: all cc8b da8b as8b eightbit-explorer check test test-tools test-c emulator help

all:
	$(CARGO) build --release --manifest-path $(MANIFEST) --bins

cc8b da8b as8b eightbit-explorer:
	$(CARGO) build --release --manifest-path $(MANIFEST) --bin $@

check:
	$(CARGO) check --manifest-path $(MANIFEST) --all-targets

test: test-tools
	$(CARGO) test --release --manifest-path $(MANIFEST) --all-targets --no-fail-fast

test-tools:
	$(PYTHON) -B tools/test_x16_budget.py
	$(PYTHON) -B tools/test_x16_port_budget.py
	$(PYTHON) -B tools/test_install_x16_emulator.py

test-c:
	$(PYTHON) -B tools/test_c_portability.py

emulator:
	$(PYTHON) -B tools/install_x16_emulator.py

help:
	@echo "make                         Build all Rust binaries in compiler/target/release"
	@echo "make cc8b | da8b | as8b | eightbit-explorer   Build one tool"
	@echo "make check                   Type-check all Rust targets"
	@echo "make test                    Run Rust and utility tests"
	@echo "make test-tools              Run the Python utility checks"
	@echo "make emulator                Install the optional X16 emulator"
	@echo "make test-c                  Check C examples and runtime with GCC and Clang"

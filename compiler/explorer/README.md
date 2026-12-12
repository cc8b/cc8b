# Compiler explorer

Use `eightbit-explorer` to check the quality of cc8b’s generated 8-bit code
and identify compiler improvements. Run this command from the repository root.

```sh
cargo run --manifest-path compiler/Cargo.toml --bin eightbit-explorer
```

Open [127.0.0.1:8765](http://127.0.0.1:8765) and load **Byte arithmetic**.
Enter `average` under **Entry roots**, enable **Compare with O0** and click
**Compile**. Switch **Target** between **NMOS 6502** and **Z80** to inspect
the ca65 and Pasmo listings. Compare each with a handwritten routine for the
same CPU. Look for unnecessary loads, stores or wider arithmetic. Save a
small C example and the expected instruction sequence as a regression test
when fixing the compiler.

**Function costs** follows the visible assembly, including O0 and builds
without contracts. Compare code bytes and instruction counts separately.
Each emitted instruction counts once, even inside a loop. The timing column
shows 6502 cycles or Z80 T-states including the return. For **dynamic**
entries, measure the paths you care about on the target.

When translating from Z80, check the generated Z80 against the original
listing before changing targets. Load **Contract effects** to compare
the same optimization level with and without range information. Try
**Checked division · Z80** to see how runtime checks change the size
of shared arithmetic helpers.

The [Rust server](../src/bin/explorer.rs) calls the compiler directly.
See the [explorer guide](../../docs/tools/EXPLORER.md) for cost measurements,
controls and the local API.

# 6502 optimization checklist

These are follow-ups to the [Z80 machine passes](CODEGEN.md#z80). The
measurements below come from isolated experiments. No 6502 compiler change
is implied. Use the original NMOS instruction set for portable output.

## In priority order

- [ ] **Keep individual bytes of a private word in registers.** Track
  overlapping bytes by physical frame address. Start with two independent
  additions of corresponding unsigned byte fields. Use `eligible_bytes` in
  `register_flow.rs`, the existing liveness pass and dead-store removal.
  Keep all externally visible reads and writes in order. Check the lifetime
  of X and Y and the final flags. Exclude address-taken or volatile storage.
  The hand-written example below saves 22 bytes and 32 cycles per occurrence.
- [ ] **Share cold argument setup that ends in a call.** In
  `targets/mos6502/backend/outline.rs`, try grouping identical immediate loads and a
  direct `JSR`. Replace each site with a `JSR` to one copy of the setup
  ending in `JMP callee`. This costs three extra cycles per execution and
  uses the original return address. A trial link with 13 groups and 113
  sites reduced a balanced image from 24,862 to 24,687 code bytes. This is
  a link measurement only. Check execution before enabling it.
- [ ] **Simplify register copies and branch assignments.** Remove the second
  transfer in adjacent `TAX / TXA` and `TXA / TAX` pairs when no other edge
  enters the pair. Both transfers set N and Z from the same byte. Hoist a
  load across carry or overflow tests only when its destination is safe.
  Loads change N and Z. For a known immediate followed by an unconditional
  jump, try a guaranteed short `BEQ` or `BNE` and recheck branch distance and
  page penalties. The NMOS 6502 has no conditional subroutine call.
- [ ] **Use the stack for a final single-use accumulator spill.** Compare
  absolute `STA / LDA` at 6 bytes and 8 cycles with `PHA / PLA` at 2 bytes
  and 7 cycles. A zero-page pair already takes 6 cycles. Require a private
  cell, a single entry and exit, balanced nesting and no stack observers.
  Preserve N and Z. Reject interrupt-sensitive or unprovable cases.
- [ ] **Allow shared blocks with internal calls.** Extend the emitted stack
  analysis to include jump-only helpers, calls reached from shared blocks,
  live pushes, indirect switch targets and the 16-byte interrupt reserve.
  Recompute the bound after rewriting. Keep the existing simpler plan if
  depth cannot be proven or the linked program grows.
- [ ] **Jump directly to handlers in a dispatch loop.** Look for table
  entries whose entire arm is a direct call and a branch to one common
  continuation. On a 6502, try a single `JSR` to a dispatch stub ending
  in an indirect `JMP`. Each handler's `RTS` then returns to the loop.
  Prove that argument registers, status flags and live temporaries survive
  the lookup. Account for the NMOS indirect jump page boundary, the extra
  stack depth of any remaining complex arms and all alternate entries.
  Include the cost of storing a target address and reloading arguments
  when comparing the candidates.

## Packed-add reference

For two byte pairs in absolute RAM, read both left fields, then both right
fields, then write the two outputs. Each sum wraps independently. This
straight-line reference assumes X and Y are free and decimal mode is clear.

```asm
    lda left
    ldx left+1
    clc
    adc right
    tay
    txa
    clc
    adc right+1
    sty out
    sta out+1
    rts
```

| Kernel including return | Bytes | Instructions | Cycles |
| --- | ---: | ---: | ---: |
| Generated | 45 | 21 | 70 |
| Handwritten | 23 | 11 | 38 |

The experiment exercised 65,536 input pairs and compared ordered reads and
writes. Make this a permanent regression test before landing the pass.
Include independent overflow in each field, aliases, partial writes, live
registers, volatile access and branch joins.

## Acceptance checks

For each change, compare output with the pass disabled, enabled without
outlining, size-first and with a freshly trained 6502 profile. Count final
linked bytes, static instructions, dynamic instructions, cycles including
page crossings, peak stack and RAM. Compare host snapshots, input traces,
all memory guards and interrupt-driven timing on the target. Retain only
[profile hints that change the release assembly](CODEGEN.md#training-an-embedded-profile).

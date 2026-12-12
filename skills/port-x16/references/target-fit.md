# Will the port run well?

Identify the source version, platform revision, timing standard, required
controllers, screen mode and user priorities. Ask only when ambiguity
would change a consequential decision. Preserve a useful distinction between
a faithful conversion, an adaptation and a technical demonstration.

## Evidence to collect

| Constraint | Useful evidence | Warning sign |
| --- | --- | --- |
| CPU | Target cycles for the busiest repeatable update plus presentation, IRQs and audio | Frame queue grows, or even a lower bound exceeds the available time |
| CPU memory | Loaded bytes, live code, initialized data, BSS, scratch, stack depth and simultaneously visible banks | Code or live assets cross into I/O, two banks needed at the same address, no space for loader overlap |
| Video | Visible orientation and dimensions, tile variants, dirty writes, sprites on the densest row and hardware priority rules | Per-pixel CPU redraw, mid-line effects, or sprite fetch demand exceeds the display budget |
| Sound | Polyphony, timbre, sample data and refill deadline with video active | Mixing and data transfers consume more time than remains, audible gaps or dropped voices |
| Input | Sample rate, directional gates, debounce, simultaneous devices and special peripherals | A required controller cannot be represented without changing behavior |
| Fidelity | Matching state at recorded inputs, comparison frames, transition lengths and audio events | A proposed speedup drops behavior that affects the result |

For each quantity record **measured**, **estimated**, or **unknown**, the
workload and the evidence. A hard limit can be established from a lower
bound. An average cannot establish peak safety. Treat startup, occasional
stage loads, and sustained operation separately. Apply throughput checks
to the busiest repeatable interval and latency checks to individual frames.

## Separate translation quality from destination fit

For a supported source CPU, [recompile the C for that CPU](../../cc8b-c/references/source-comparison.md)
and compare the same routine, its callers and shared helpers with the
original. This isolates costs introduced by the translation or compiler.
For example, investigate a new Z80 word division where a byte lookup once
sufficed. Then measure the 6502 version with the real X16 adapter active.
A close source match gives no guarantee of meeting the X16 tick deadline.

## Compute a fresh budget per target

1. Divide target clocks/second by required simulation ticks/second. Use the
   actual fractional cadence. For variable rates use the shortest deadline.
   When simulation and refresh differ, budget frames containing multiple
   updates as well as the long-term average.
2. Subtract bus steals and reserved time unless the measurement already
   includes them. Sum target costs for application logic, display work, input,
   audio, interrupts and bank switches. Keep CPU cycles, Z80 T-states, video
   clocks and wall time in separate columns. Never scale Z80 instructions by
   the MHz ratio to predict 6502 work.
3. Compare memory **per region and lifetime**. Report the largest contiguous
   block and the bank that must be visible during each operation. Compression
   reduces the file size. Only a different run-time representation or lifetime
   reduces resident memory. Account for the decompressor and staging buffers.
4. Count actual transfer work. For example, a full 320×240 image at 4 bpp
   takes 38,400 bytes. On the X16 a simple constant-value loop spending [four
   cycles per absolute VERA store](https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%20Appendix%20C%20-%2065C02%20Processor.md#sta) already needs 153,600 cycles for those
   stores, before any pixel generation. At 60 ticks/s an 8 MHz CPU gets
   about 133,333 cycles. Try a tile layer, incremental updates or a measured
   hardware-assisted transfer. This lower bound applies only to the
   specified CPU store strategy.
5. If a critical number is missing, build the smallest discriminating test.
   Time a busy frame with synthetic worst-case objects, a representative
   upload and active sound. Watch the backlog over consecutive bursts.
   Avoid universal percentage cutoffs.

## Hardware starting points

| Target | First limits to verify |
| --- | --- |
| [Commander X16](https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2001%20-%20Overview.md) | 8 MHz baseline, [fixed RAM, I/O and 8 KiB bank window](https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2008%20-%20Memory%20Map.md), [VERA map and sprite fetches](https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md), VERA port contention and PCM refills. |
| Commodore 64 | Identify the [VIC-II](https://www.c64-wiki.com/wiki/VIC-II) revision. A typical PAL machine has 312 × 63 = 19,656 gross cycles per video frame. A common NTSC variant has 263 × 65 = 17,095. [Bad lines](https://www.cebix.net/VIC-Article.txt) and sprite DMA reduce CPU time. Check eight sprites per scanline, the VIC bank and SID voice use. Standard bitmap modes give 320×200 with two colors per 8×8 cell or 160×200 in multicolor mode. |
| [Atari 8-bit](https://www.atarimax.com/jindroush.atari.org/atanttim.html) | Start from 114 bus clocks per scanline. Subtract ANTIC display-list, playfield, player/missile and refresh costs for the chosen mode. Budget display-list interrupts and POKEY updates. |
| Z80 system or other hardware | Identify the board. Verify its clock, wait states, mapped and banked regions, frame interrupt, display transfer method and audio processors. A CPU family alone does not define a platform. |

Use current documentation for the exact target. If data differs between
sources, identify the revision and test it. Budget additional CPU cores or
dedicated hardware by the work the new adapter must take over.

## How to advise the user

Give the most consequential result first. A useful recommendation might read like this.

> I’d measure the busiest screen before committing to this C64 port.
> At 50 updates per second a PAL machine gets about 19,700 gross cycles
> per update. If the screen copy alone takes 20,000 cycles, full redraws
> will fall behind. We could time an update that writes only changed cells
> while the audio and sprites are active.

For a promising fit, identify the piece that still needs proof. A program with
a reusable tile grid and sparse sprite motion can be an excellent X16
candidate even if its original board ran multiple CPUs. For a likely poor
fit explain which change would help, how it would look or sound, and which
requested property it affects. Let the user choose whether to accept that
change. If the user wants the challenge anyway, continue with a focused proof
and report the result honestly.

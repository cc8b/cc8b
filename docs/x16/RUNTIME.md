# Timing, controls and sound on the Commander X16

Give the core one entry point that advances exactly one board tick using a
snapshot of its input ports. The X16 adapter decides when to call it, how to
make that snapshot and how to turn the result into sound and a [picture](VIDEO.md).
Recalculate the [memory budget](README.md#3-budget-the-whole-machine) and
timing for the chosen workload and CPU speed.

## Schedule the board clock

Keep the update period independent of the display refresh. For example, a
50 Hz update driven by a 60 Hz display would run 20% too fast if called on
every refresh. For a fixed 8 MHz CPU, one possible timer schedule is

```text
cycles per update = CPU Hz × seconds per update
                  = 8,000,000 × 0.020 = 160,000
VIA periods       = 4 × 40,000 cycles
T1 latch          = 40,000 − 2 = 39,998
```

Each period fits the 16-bit [VIA timer][via]. Set VIA1
`$9F0B` to `(ACR & $3F) | $40` for continuous operation with PB7 disconnected
from the timer. Write the latch low byte to `$9F04`, then high to `$9F05` to
start counting. Write `$C0` to `$9F0E` to enable T1 interrupts. The steady
period includes two extra clocks. Check that the chosen emulator models them.

On each expiration, test bit 6 of `$9F0D` and read `$9F04` to acknowledge it.
Every fourth expiration increments the pending update count, saturating at
`$FF`. For a board running at `p/q` updates per second and a timer faster
than the board, an integer accumulator avoids rounding each interval.

```text
on each timer expiration:
    phase += timer_period_in_cycles × p
    if phase >= cpu_hz × q:
        phase -= cpu_hz × q
        queue_one_update()
```

Reduce the ratio and choose a counter wide enough for the sum. Keep the
interrupt handler short. In the foreground, claim one pending tick with
interrupts briefly masked. Then read input, advance state, update sound
parameters and present the frame. Count a completed frame only after
presentation.

Check two deadlines separately.

- **Timer service.** A single flag records T1 expiration. Two expirations
  before acknowledgement can look like one. Keep the worst delay to
  acknowledgement below 40,000 cycles (5 ms), including masked sections,
  other interrupt work and the KERNAL.
- **Update throughput.** All work must average under 160,000 cycles per tick.
  Track the peak queue depth. If a new port falls behind, consider skipping
  redundant presentations while processing every tick. Catch-up
  reads the current controller state repeatedly. For exact replay, record a
  snapshot for each tick.

## Translate input once per update

The default KERNAL handler scans controllers. Call [`joystick_get`][joy]
at `$FF56` with A = 0 for the keyboard joystick or 1–4 for a physical port.
If replacing the default interrupt handler, call `joystick_scan` at
`$FF53` before reading. In A, bits 0–5 are Right, Left, Down, Up, Start
and Select. A cleared bit means pressed. Combine devices with AND.
For a one-shot action use `old_raw & ~new_raw & mask`. Handle opposing
directions deliberately since the keyboard can produce both at once.

[GETIN][getin] at `$FFE4` with the keyboard selected consumes one queued
character or returns zero. It carries no key-release information. Use the
controller state for held actions and queued characters for text. To turn a
single event into a pulse, keep a countdown in the input adapter. Choose its
width from the receiving program's debounce logic. Check the resulting port
bytes over several ticks before debugging higher-level behavior.

## Share the machine with the KERNAL

Keep the interrupt code, stack and shared counters visible across bank
changes. The [X16 memory map][memory] places an 8 KiB RAM window at
`$A000–$BFFF` selected by `$00` and a 16 KiB firmware/cartridge window at
`$C000–$FFFF` selected by `$01`. Reserve RAM bank 0 for the system.
If an interrupt switches RAM banks, save the interrupted bank first and
restore it before returning. Reserve separate zero-page scratch for the
interrupt handler, adapter and compiler.

After loading, clear only the linked BSS and present the initial screen.
With interrupts masked, save the [CINV vector][cinv] at `$0314–$0315`,
install the new handler, prime audio and start T1. Then enable interrupts.

1. The KERNAL has already stacked A, X and Y. Clear decimal mode and avoid
   calls into C that could overwrite interrupted compiler scratch. Final
   `RTI` restores the interrupted flags, including decimal mode.
2. Check T1, audio low and VSYNC independently. Several can be pending
   together. [VERA][irq] uses `$9F26` for enables and `$9F27` for status.
   Acknowledge only owned write-one-to-clear bits. Refilling the FIFO clears
   the audio condition. The saved KERNAL handler handles VSYNC.
3. For VSYNC, save the RAM bank, VERA CTRL and **both** address triplets at
   `$9F20–$9F22`, selecting them with CTRL bit 0. Build a second
   interrupt frame so the old handler's `RTI` returns to restoration code.
   A plain `JSR` would supply the wrong stack layout. This protects interrupted
   VRAM transfers while retaining keyboard and joystick scans. Ports using
   [VERA FX][fx] also need to suspend and restore FX behavior across such access.

## Choose the sound path

| Device | Good fit | Work for the adapter |
| --- | --- | --- |
| [VERA PSG][psg] | Pulse, saw, triangle and noise effects | Allocate up to 16 voices. Write four bytes per voice at VRAM `$1F9C0 + 4 × voice`. Set output channels and volume. Coordinate VERA address use with graphics. |
| [YM2151][ym] | FM music or effects with authored patches | Assign eight four-operator channels, track patches in RAM and schedule key-on and key-off events. |
| [VERA PCM][pcm] | Samples, custom waveforms or an original board mixer | Produce signed samples continuously. Budget for both mixing and FIFO writes. |

For the PSG, `round(Hz × 131072 / 48828.125)` gives the frequency word.
A4 at 440 Hz gives 1181. For direct YM writes, put one routine in charge.
Wait for bit 7 of `$9F41` to clear, select the register at `$9F40`, allow
at least the [recommended 10 CPU cycles][ym-timing] and write data to
`$9F41`. Queue bursts in the foreground to keep busy waits out of the IRQ.

### Budget a PCM mixer

Stop playback with `$9F3C = 0`, reset the FIFO and select format and gain
at `$9F3B`, prime the FIFO via `$9F3D` and start playback. For 16-bit
samples write the low byte first. AFLOW (status bit 3) stays asserted below
1,024 bytes in the 4 KiB FIFO.

```text
sample frames/s = 48,828.125 × RATE / 128       (RATE 1–128)
bytes/s         = sample frames/s × channels × bytes per channel sample
buffer time     = queued bytes / bytes per second
cycles/s        = cycles per refill × sample frames/s / frames per refill
```

At RATE 32, 16-bit mono consumes 24,414.0625 bytes/s. The threshold
represents about 41.94 ms of queued audio. A 64-sample refill adds 5.24 ms.
Measure the cost of one refill with all voices active. Charge multiple
refills to an update when their deadlines coincide. Keep oscillator phase
across refills and publish complete parameter sets so the mixer cannot read
a partially updated voice.

## Leave the machine usable

Offer an exit key and a deliberate controller chord. Detect the chord on
one physical controller before combining device states. Suppress conflicting
actions until the buttons are released.

Disable and acknowledge owned interrupts, stop PCM, clear the FIFO and
silence active PSG and FM voices. Restore CINV and any saved bank selectors.
A returnable program must preserve its caller's stack, banks, vectors and
device state. If startup reuses BASIC's workspace or stack, plan an explicit
reset path and document the loss of the previous session.

## Verify the port

Use the project's own test harness. Match each check to the
[emulator features it needs](MCP.md).

- Compare deterministic input traces, program state and audio samples first.
  Repeat with VIA interrupts active. Check whether the testbench advances
  raster and audio clocks.
- In a live run, watch completed and pending ticks, stack headroom, bank
  guards and constant data. Locate counters in the linker map. Expect
  refills to advance while the empty count stays zero. Listen for gaps too.
- Exercise opposite directions, held and released controls,
  both exit paths and a second launch. Confirm a usable prompt and silence
  after exit. Repeat on hardware before claiming hardware compatibility.

[via]: https://www.westerndesigncenter.com/wdc/documentation/w65c22.pdf#page=18
[joy]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2005%20-%20KERNAL.md#joystick
[getin]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2005%20-%20KERNAL.md#channel-io
[cinv]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2005%20-%20KERNAL.md#kernal-vectors
[memory]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2008%20-%20Memory%20Map.md
[irq]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#interrupts
[fx]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#vera-fx
[psg]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#programmable-sound-generator-psg
[pcm]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#pcm-audio
[ym]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2011%20-%20Sound%20Programming.md#ym2151-opm-fm-synthesis
[ym-timing]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2011%20-%20Sound%20Programming.md#write-timing

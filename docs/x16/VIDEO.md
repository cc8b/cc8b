# Porting tile graphics to VERA

Keep the board's tile bytes, color codes and sprite records in their original
order wherever the program reads them. Give the X16 adapter one job per frame.
It converts that state into a visible field with origin at the upper left,
then writes changed map entries and sprite attributes to VERA. The
[worked memory budget](README.md#3-budget-the-whole-machine) shows how to divide
VRAM between graphics, maps and a copy of the last frame's cells.

## Lay out a custom field

Start with the **visible** width and height after cropping and rotating the
board output. Record the source addresses of all four corners and a known
string of text. If adjacent letters are 32 bytes apart in descending order,
a linear copy of display RAM will put them in the wrong places.

For each axis, divide visible pixels by the tile dimension and round up.
VERA accepts 8 or 16 pixels per axis and maps of 32, 64, 128 or 256 cells
per axis. Choose the smallest map that covers the field and any scroll
margin. Use its full width as the row stride. Check that the whole allocation
fits in [usable VRAM][vram] before setting the [layer registers][layers].

```text
map bytes   = 2 × map_width × map_height
cell address = map_base + 2 × (row × map_width + column)
tile bytes  = tile_width × tile_height × bits_per_pixel / 8
tile address = tile_base + tile_number × tile_bytes
```

For example, a 40×24 field of 8×8 tiles needs a 64×32 map, or 4,096 bytes.
At base `$06000`, column 3 of row 5 starts at `$06286`. For 4 bpp, set
`Lx_CONFIG=$12`, `Lx_MAPBASE=$30` and, if tile pixels start at zero,
`Lx_TILEBASE=$00`. Align maps to 512 bytes, tile graphics to 2,048 and sprite
images to 32. Keep addresses at least 17 bits wide through the calculation.

## Convert colors and tile attributes

Decode source bitplanes and rotate the pixels once in the asset converter.
Pack 4 bpp rows left to right, two pixels per byte, left pixel in the high
nibble. With `T256C` clear, a [2/4/8 bpp map entry][tiles] uses these bytes.
Here `t` is a tile number from 0 to 1023, `p` a palette offset from 0 to 15,
and `h` and `v` are single-bit flip flags.

```text
byte 0 = t & $ff
byte 1 = (p << 4) | (v << 3) | (h << 2) | (t >> 8)
```

Tile `$2AB` with horizontal flip and offset 3 becomes `AB 36`. Pixel 0 is
transparent. Pixels 1–15 select `16 × p + pixel`, so pixel 5 uses color 53.
Values 16–255 in 8 bpp art pass through unchanged. Give opaque black a
nonzero pixel value if it must hide a sprite. When the board's color lookup
changes which pixels disappear, generate distinct pixel variants and include
them in the tile count. For example, a source pixel that is black in one
palette and transparent in another needs distinct packed values.

Convert each eight-bit RGB channel with `(channel + 8) // 17`. Write
`(green << 4) | blue`, then `red`, at [palette][palette] address
`$1FA00 + 2 × color`. Both layers and all sprites share those 256 entries.

## Place sprites and choose priority

Convert the board's anchor to a **top-left corner in unscaled field pixels**.
For a centered 16×16 sprite subtract 8 from each coordinate. For a 180°
screen flip use `(W - width - x, H - height - y)` and toggle both flip bits.
Skip any transform the program already applied. After a quarter turn the source
horizontal and vertical flip axes exchange roles.

Each of 128 [sprite records][sprites] starts at `$1FC00 + 8 × slot`. Let
`a = image_address >> 5`. For each dimension, 8, 16, 32 and 64 pixels have
size codes 0, 1, 2 and 3 respectively.

| Bytes | Encoding |
| --- | --- |
| 0–1 | Low byte of `a`, then `(a >> 8) & 15`. Set bit 7 of byte 1 for 8 bpp. |
| 2–3, 4–5 | X then Y, each masked to 10 bits and stored low byte first. |
| 6 | Collision mask in bits 7–4, depth in 3–2, vertical flip in 1, horizontal flip in 0. |
| 7 | Height code in bits 7–6, width code in 5–4, palette offset in 3–0. |

Depth 0 disables a slot, 1 places it behind layer 0, 2 between the layers
and 3 above both. At equal depth the lower slot wins. For example, a 16×16
4 bpp image at `$02000`, positioned at `(-3,24)` with horizontal flip, depth 2
and palette offset 3, encodes as `00 01 FD 03 18 00 09 53`. Clear disabled
slots when the object count falls. If the board wraps at 256 pixels, allocate
a second slot offset by 256 where needed. VERA's ten-bit position alone
cannot reproduce that seam.

## Budget a tile display

This 320×192 example uses a 40×24 view into a 64×32 map, 4 bpp images
and a two-byte shadow for each map cell. The shadow lets the adapter skip
writes for cells that have not changed.

| VRAM | Contents | Bytes |
| --- | --- | ---: |
| `$00000–$01FFF` | 256 × 8×8 tiles | 8,192 |
| `$02000–$05FFF` | 128 × 16×16 sprite images | 16,384 |
| `$06000–$06FFF` | One 64×32 map | 4,096 |
| `$07000–$07FFF` | Shadow of the last presented cells | 4,096 |

That is **32 KiB** before extra palette variants or a second map. Count
simultaneous sprite slots separately, including wrap copies. Check
background color zero independently from sprite transparency.

For equal [scale registers][scale] `S`, one logical pixel spans `128 / S`
output pixels on average. Start at
`ceil(max(128 × W / 640, 128 × H / 480))`. Here `S = 64` gives a 640×384
picture with 48 blank lines above and below. With `DCSEL=1`, horizontal
window values use four-pixel steps and vertical values use two-line steps.
Set horizontal start and stop to 0 and 160 and vertical start and stop to
24 and 216. With `DCSEL=0`, set both scale registers to 64. Verify the
boundaries on the target, especially when rounding to register units.

## Upload a run from C

The [video memory intrinsics](../tools/CC8B.md#video-memory-transfers) write
a run of bytes. For example, to send a prepared row of 40 two-byte entries
and clear the remaining 24 cells of a 64-cell map row at `$16000`, use

```c
#include <stdint.h>
#include <cc8b_video.h>
uint8_t row[80];

void send_row(void)
{
    eb_vram_copy(1u, 0x6000u, row, 80u);
    eb_vram_fill(1u, 0x6050u, 0u, 48u);
}
```

Compile the snippet as `row.c` from the project root.

```sh
compiler/target/release/cc8b --whole-program --target 6502 \
  -DCC8B_VIDEO_X16 --entry send_row row.c -o row.asm
```

Use bank 0 or 1. Before calling, select address generator 0, turn off FX
and ensure the source RAM stays mapped. Keep interrupt handlers and other
users off that generator for the entire transfer. Each nonempty call sets
[ADDR0 and its unit increment][ports], writes DATA0 once per byte and
leaves ADDR0 advanced. It leaves CTRL and ADDR1 alone. A count of zero
performs no register access. Split at bank boundaries and after 255 bytes.

For a 16-byte aligned-source example in
[`video.rs`](../../compiler/tests/video.rs), the linked routine including
setup and return is 29 bytes and runs in 265 cycles without page crossings.
Measure the actual row with its source alignment and branch placement.
For isolated cells, compare the cost of address setup with combining nearby
changes into one run. Test a write across a page boundary in each bank and
check guard bytes on either side in a live VRAM dump.

## Update and verify

1. Hide the layers and sprites during setup. Upload art and palette once,
   clear maps, scroll registers and unused slots, then publish the first frame.
   Keep graphics below `$1F9C0` where the PSG, palette and sprite tables begin.
2. Compare each source cell with its shadow or track writes in the core.
   Batch adjacent changes through [VERA's data ports][ports]. For byte
   increment 1, write `$10 | (address >> 16)` to `ADDRx_H`. A changed palette
   lookup, graphics bank or flip can invalidate a whole map even when its
   tile bytes match. Measure full redraws separately from steady frames.
3. Assign one owner to each port. If an interrupt or KERNAL call can touch
   VERA, preserve `CTRL`, both address triples including increments, and the
   [RAM bank][memory] at `$00`. Switching that bank remaps `$A000–$BFFF`
   under live pointers. See [interrupt handling](RUNTIME.md#share-the-machine-with-the-kernal).
4. Compare output pixels against an independent host renderer at VERA color
   precision. Check both orientations, overlaps, negative positions and seams.
   For every local output coordinate `u`, compute `floor(u × S / 128)`.
   Require coverage of every source row and column and mask any extra samples.
   Follow the pixel comparison with a [live emulator capture](MCP.md) to
   catch partial writes and timing problems a register model misses.

[vram]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#vram-address-space-layout
[layers]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#layer-01-registers
[tiles]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#tile-mode-248-bpp
[palette]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#palette
[sprites]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#sprite-attributes
[scale]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#display-composer
[ports]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md#video-ram-access
[memory]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2008%20-%20Memory%20Map.md#banked-memory

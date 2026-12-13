#ifndef CC8B_HW_H
#define CC8B_HW_H
#include <stdint.h>
#include <cc8b_hw_display.h>

/* A compile-time vocabulary for a port's adapter. No device tables,
 * controller structs, runtime dispatch or storage are allocated here.
 * Bind only the operations the program needs BEFORE including its C file.
 * Use functions or macros that evaluate each argument exactly once.
 *
 * EB_HW_TILE_STRIDE(width)         EB_HW_TILE_OFFSET(column, row, stride)
 * EB_HW_TILE_READ(cell)             EB_HW_TILE_WRITE(cell, code)
 * EB_HW_COLOR_READ(cell)            EB_HW_COLOR_WRITE(cell, palette)
 * EB_HW_TILE_ADDR(cell)             EB_HW_COLOR_ADDR(cell)
 * EB_HW_TILE_READ_AT(addr)          EB_HW_TILE_WRITE_AT(addr, code)
 * EB_HW_COLOR_READ_AT(addr)         EB_HW_COLOR_WRITE_AT(addr, palette)
 * EB_HW_SPRITE_WRITE(slot, x, y, image, palette)   EB_HW_SPRITES_CLEAR()
 * EB_HW_AUDIO_PLAY(lane, cue, flags)              EB_HW_AUDIO_STOP(lane)
 * EB_HW_AUDIO_COMMAND(command, value)             EB_HW_AUDIO_VOLUME(level)
 * EB_HW_AUDIO_COMMIT()             publish an ordered group of updates
 * EB_HW_VOICE_WRITE(channel, waveform, phase_step, volume)
 * EB_HW_ACTIONS(player)             EB_HW_SYSTEM()
 *
 * Optional operations for live changes. Configure the regions, graphics,
 * instruments and device timing in the adapter during setup.
 *
 * EB_HW_DISPLAY_VBLANK(enabled)    request a frame event during blanking
 * EB_HW_DISPLAY_LINE(line)         schedule a recurring source scanline
 * EB_HW_DISPLAY_LINE_CANCEL()      stop the scanline events
 * EB_HW_KEY()                       held ASCII key, zero when released
 * EB_HW_SCROLL(region, x, y)        absolute view origin in logical pixels
 * EB_HW_SPRITE_FLAGS(slot, flags)   set all attributes for this slot
 * EB_HW_SPRITE_OVERLAP(group)       latched hits for slots group*8 .. +7
 * EB_HW_VOICE_PATCH(channel, patch)
 * EB_HW_VOICE_MODULATION(channel, modulator, depth)
 * EB_HW_VOICE_PULSE(channel, width)
 * EB_HW_VOICE_ENVELOPE(channel, attack, decay, sustain, release)
 * EB_HW_VOICE_GATE(channel, on)     ordered key-off (0) or key-on (1)
 *
 * Capture each input or collision latch once at the source sampling point.
 * Publishing a sprite must never be the only update to simulation state.
 * Preserve gate edges even when several occur during a single tick.
 *
 * Cells are zero-based logical offsets in a plane, never bus addresses.
 * For repeated access to one plane, keep the opaque uint16_t returned
 * by its pure ADDR operation. Only use it with that plane's *_AT macros.
 * The adapter still owns banking, auto-increment and all device effects.
 * Slots, coordinates, image IDs, voice units and timing belong to the
 * source program. Map them to the target layout in the adapter.
 * Input is active high. Player 0 and player 1 are sampled independently.
 */
#define EB_ACTION_UP      0x01u
#define EB_ACTION_LEFT    0x02u
#define EB_ACTION_DOWN    0x04u
#define EB_ACTION_RIGHT   0x08u
#define EB_ACTION_PRIMARY 0x10u
#define EB_ACTION_SECOND  0x20u
#define EB_SYSTEM_START1  0x01u
#define EB_SYSTEM_START2  0x02u
#define EB_SYSTEM_COIN1   0x04u
#define EB_SYSTEM_COIN2   0x08u
#define EB_SYSTEM_SERVICE 0x10u

/* Complete attribute byte when EB_HW_SPRITE_FLAGS is used. Zero hides a
 * slot. Coordinates (including any high X bit) stay in SPRITE_WRITE. */
#define EB_SPRITE_VISIBLE    0x01u
#define EB_SPRITE_FLIP_X     0x02u
#define EB_SPRITE_FLIP_Y     0x04u
#define EB_SPRITE_DOUBLE_X   0x08u
#define EB_SPRITE_DOUBLE_Y   0x10u
#define EB_SPRITE_BEHIND_BG  0x20u
#define EB_SPRITE_MULTICOLOR 0x40u
#define EB_KEY_NONE          0x00u

/* Combine oscillator bits for layered timbres, or use EB_WAVE_PATCH
 * alone to play the selected instrument. VOICE_GATE controls note edges. */
#define EB_WAVE_NONE         0x00u
#define EB_WAVE_TRIANGLE     0x01u
#define EB_WAVE_SAW          0x02u
#define EB_WAVE_PULSE        0x04u
#define EB_WAVE_NOISE        0x08u
#define EB_WAVE_PATCH        0x10u

/* Playback flags. Lane and cue IDs are source-defined bytes. */
#define EB_AUDIO_ONCE        0x00u
#define EB_AUDIO_LOOP        0x01u

/* Request a hardware map width in cells. An adapter can supply its own
 * constant expression before including this header. Choose the smallest
 * supported pitch that fits, or zero if no map fits. A packed RAM plane
 * has no padding. CPU selection alone never selects a video device. */
#ifndef EB_HW_SELECT_TILE_STRIDE
#if defined(CC8B_VIDEO_X16) || (defined(COMMANDER_X16) && COMMANDER_X16)
#if defined(CC8B_VIDEO_C64) || defined(__C64__)
#error Select only one tile map layout
#endif
#define EB_HW_SELECT_TILE_STRIDE(w) \
    ((w) <= 32u ? 32u : (w) <= 64u ? 64u : (w) <= 128u ? 128u : (w) <= 256u ? 256u : 0u)
#elif defined(CC8B_VIDEO_C64) || defined(__C64__)
#define EB_HW_SELECT_TILE_STRIDE(w) ((w) <= 40u ? 40u : 0u)
#else
#define EB_HW_SELECT_TILE_STRIDE(w) (w)
#endif
#endif

/* Require a positive constant width, a word-sized pitch, and enough room
 * for every column. A C99 bit-field width has to be constant. The outer
 * sizeof makes cc8b fold the entire selection even at -O0. Neither type
 * creates an object. Custom adapters get the same checks. */
#define EB_HW_CHECK_TILE_STRIDE(width, pitch) \
    ((uint16_t)sizeof(uint8_t[(pitch) + 0u * sizeof(struct { \
        _Bool fixed_stride : ((width) > 0 && (pitch) >= (width) && (pitch) <= 65535u) ? 1 : -1; \
    })]))
#define EB_HW_TILE_STRIDE(width) EB_HW_CHECK_TILE_STRIDE(width, EB_HW_SELECT_TILE_STRIDE(width))

/* Pure row-major geometry. Save the result once for all tile and color
 * accesses to this cell. Stride is in cells, coordinates are bytes, and
 * the caller checks bounds. Use a local mapping for rotated/split maps.
 * Pass the selected hardware pitch, or the actual packed RAM pitch. */
#define EB_HW_TILE_OFFSET(column, row, stride) \
    ((uint16_t)((uint16_t)(uint8_t)(row) * EB_HW_CHECK_TILE_STRIDE(1, stride) + (uint8_t)(column)))

/* Optional direct, contiguous 16-bit video windows. The platform supplies
 * the base for each plane and owns its entire extent. Use custom operations
 * instead for banked devices, strided displays or write-only ports.
 */
#if defined(EB_HW_TILE_BASE) || defined(EB_HW_COLOR_BASE)
#ifdef __EIGHTBIT__
#define EB_HW_AT(addr) (*(volatile uint8_t *)(uint16_t)(addr))
#else
#include <eightbit.h>
#define EB_HW_AT(addr) (*toptr((uint16_t)(addr)))
#endif
#define EB_HW_CELL(base, cell) EB_HW_AT((base) + (cell))
#endif

/* With a mapped plane only ADDR adds the base. An existing custom
 * cell-based adapter gets identity addressing, including when its hooks
 * are defined later. It may instead supply a pure ADDR and *_AT hooks.
 * Never infer that a write-only device can be read. */
#ifdef EB_HW_TILE_BASE
#if defined(EB_HW_TILE_READ) || defined(EB_HW_TILE_WRITE) || defined(EB_HW_TILE_ADDR) || defined(EB_HW_TILE_READ_AT) || defined(EB_HW_TILE_WRITE_AT)
#error Choose a tile base or custom tile operations
#endif
#define EB_HW_TILE_ADDR(cell) ((uint16_t)(EB_HW_TILE_BASE + (cell)))
#define EB_HW_TILE_READ_AT(addr) EB_HW_AT(addr)
#define EB_HW_TILE_WRITE_AT(addr, value) (EB_HW_AT(addr) = (value))
#endif

#ifndef EB_HW_TILE_ADDR
#if defined(EB_HW_TILE_READ_AT) || defined(EB_HW_TILE_WRITE_AT)
#error Supply EB_HW_TILE_ADDR with custom addressed operations
#endif
#define EB_HW_TILE_ADDR(cell) ((uint16_t)(cell))
#define EB_HW_TILE_READ_AT(addr) EB_HW_TILE_READ(addr)
#define EB_HW_TILE_WRITE_AT(addr, value) EB_HW_TILE_WRITE(addr, value)
#else
#if defined(EB_HW_TILE_READ_AT) && !defined(EB_HW_TILE_READ)
#define EB_HW_TILE_READ(cell) EB_HW_TILE_READ_AT(EB_HW_TILE_ADDR(cell))
#endif
#if defined(EB_HW_TILE_WRITE_AT) && !defined(EB_HW_TILE_WRITE)
#define EB_HW_TILE_WRITE(cell, value) EB_HW_TILE_WRITE_AT(EB_HW_TILE_ADDR(cell), value)
#endif
#endif

#ifdef EB_HW_COLOR_BASE
#if defined(EB_HW_COLOR_READ) || defined(EB_HW_COLOR_WRITE) || defined(EB_HW_COLOR_ADDR) || defined(EB_HW_COLOR_READ_AT) || defined(EB_HW_COLOR_WRITE_AT)
#error Choose a color base or custom color operations
#endif
#define EB_HW_COLOR_ADDR(cell) ((uint16_t)(EB_HW_COLOR_BASE + (cell)))
#define EB_HW_COLOR_READ_AT(addr) EB_HW_AT(addr)
#define EB_HW_COLOR_WRITE_AT(addr, value) (EB_HW_AT(addr) = (value))
#endif

#ifndef EB_HW_COLOR_ADDR
#if defined(EB_HW_COLOR_READ_AT) || defined(EB_HW_COLOR_WRITE_AT)
#error Supply EB_HW_COLOR_ADDR with custom addressed operations
#endif
#define EB_HW_COLOR_ADDR(cell) ((uint16_t)(cell))
#define EB_HW_COLOR_READ_AT(addr) EB_HW_COLOR_READ(addr)
#define EB_HW_COLOR_WRITE_AT(addr, value) EB_HW_COLOR_WRITE(addr, value)
#else
#if defined(EB_HW_COLOR_READ_AT) && !defined(EB_HW_COLOR_READ)
#define EB_HW_COLOR_READ(cell) EB_HW_COLOR_READ_AT(EB_HW_COLOR_ADDR(cell))
#endif
#if defined(EB_HW_COLOR_WRITE_AT) && !defined(EB_HW_COLOR_WRITE)
#define EB_HW_COLOR_WRITE(cell, value) EB_HW_COLOR_WRITE_AT(EB_HW_COLOR_ADDR(cell), value)
#endif
#endif

#endif

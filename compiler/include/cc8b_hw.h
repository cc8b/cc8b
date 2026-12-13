#ifndef CC8B_HW_H
#define CC8B_HW_H
#include <stdint.h>

/* A compile-time vocabulary for a port's adapter. No device tables,
 * controller structs, runtime dispatch or storage are allocated here.
 * Bind only the operations the program needs BEFORE including its C file.
 * Use functions or macros that evaluate each argument exactly once.
 *
 * EB_HW_TILE_READ(cell)             EB_HW_TILE_WRITE(cell, code)
 * EB_HW_COLOR_READ(cell)            EB_HW_COLOR_WRITE(cell, palette)
 * EB_HW_SPRITE_WRITE(slot, x, y, image, palette)   EB_HW_SPRITES_CLEAR()
 * EB_HW_VOICE_WRITE(channel, waveform, phase_step, volume)
 * EB_HW_ACTIONS(player)             EB_HW_SYSTEM()
 *
 * Optional operations for live changes. Configure the regions, graphics,
 * instruments and device timing in the adapter during setup.
 *
 * EB_HW_KEY()                       held ASCII key, zero when released
 * EB_HW_SCROLL(region, x, y)        absolute view origin in logical pixels
 * EB_HW_SPRITE_FLAGS(slot, flags)   set all attributes for this slot
 * EB_HW_SPRITE_OVERLAP(group)       latched hits for slots group*8 .. +7
 * EB_HW_VOICE_PULSE(channel, width)
 * EB_HW_VOICE_ENVELOPE(channel, attack, decay, sustain, release)
 * EB_HW_VOICE_GATE(channel, on)     ordered key-off (0) or key-on (1)
 *
 * Capture each input or collision latch once at the source sampling point.
 * Publishing a sprite must never be the only update to simulation state.
 * Preserve gate edges even when several occur during a single tick.
 *
 * Cells are zero-based logical offsets in a plane, never bus addresses.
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

/* Optional direct, contiguous 16-bit video windows. The platform supplies
 * the base for each plane and owns its entire extent. Use custom operations
 * instead for banked devices, strided displays or write-only ports.
 */
#if defined(EB_HW_TILE_BASE) || defined(EB_HW_COLOR_BASE)
#ifdef __EIGHTBIT__
#define EB_HW_CELL(base, cell) (*(volatile uint8_t *)(uint16_t)((base) + (cell)))
#else
#include <eightbit.h>
#define EB_HW_CELL(base, cell) (*toptr((uint16_t)((base) + (cell))))
#endif
#endif

#ifdef EB_HW_TILE_BASE
#if defined(EB_HW_TILE_READ) || defined(EB_HW_TILE_WRITE)
#error Choose a tile base or custom tile operations
#endif
#define EB_HW_TILE_READ(cell) EB_HW_CELL(EB_HW_TILE_BASE, cell)
#define EB_HW_TILE_WRITE(cell, value) (EB_HW_CELL(EB_HW_TILE_BASE, cell) = (value))
#endif
#ifdef EB_HW_COLOR_BASE
#if defined(EB_HW_COLOR_READ) || defined(EB_HW_COLOR_WRITE)
#error Choose a color base or custom color operations
#endif
#define EB_HW_COLOR_READ(cell) EB_HW_CELL(EB_HW_COLOR_BASE, cell)
#define EB_HW_COLOR_WRITE(cell, value) (EB_HW_CELL(EB_HW_COLOR_BASE, cell) = (value))
#endif
#endif

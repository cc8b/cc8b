/* Portable interface example. The output bytes below stand in for devices
 * so a test runner can verify the order and values of every transaction.
 * Select a layout at compile time, independently of the instruction set.
 */
#include <stdint.h>
#include <cc8b.h>

#include <cc8b_hw.h>

/* Adapter. Sample input exactly once. These are synthetic device layouts.
 * A real target can bind the endpoints to ports or its existing renderer.
 */
volatile uint8_t input_sample;

#ifdef PACKED_DISPLAY
/* Active-low pad, interleaved sprite records, numbered sound commands. */
volatile uint8_t sprite_records[8];
volatile uint8_t tile_command;
volatile uint8_t sound_command;

static inline uint8_t read_actions(void)
{
    uint8_t pressed = (uint8_t)~input_sample;
    return (uint8_t)(pressed & (EB_ACTION_RIGHT | EB_ACTION_PRIMARY));
}

static inline void place_player(uint8_t x)
{
    sprite_records[4] = x;  /* X of sprite 1, four bytes per record */
}

static inline void light_marker(void) { tile_command = 0x31u; }
static inline void play_chime(void) { sound_command = 7u; }

#else
/* Active-high keys, parallel X coordinates, a tone with a gate edge. */
volatile uint8_t sprite_x[2];
volatile uint8_t marker_tile;
volatile uint8_t tone_gate;

static inline uint8_t read_actions(void)
{
    return (uint8_t)((input_sample & 3u) << 3);
}

static inline void place_player(uint8_t x) { sprite_x[1] = x; }
static inline void light_marker(void) { marker_tile = 0x06u; }
static inline void play_chime(void)
{
    tone_gate = 0u;
    tone_gate = 1u;
}
#endif

/* One input device. Keep the optional second player's inputs inactive. */
#define EB_HW_ACTIONS(player) ((player) == 0u ? read_actions() : 0u)

/* Shared logic. Actions, positions and edge detection are game concepts.
 * The caller supplies the fixed tick. X wraps at the byte boundary.
 */
static CC8B_HOT uint8_t player_x;
static CC8B_HOT uint8_t prior_actions;

void port_tick(void)
{
    uint8_t actions = EB_HW_ACTIONS(0u);
    if ((actions & EB_ACTION_RIGHT) != 0u) {
        ++player_x;
    }
    place_player(player_x);
    if ((actions & EB_ACTION_PRIMARY) != 0u && (prior_actions & EB_ACTION_PRIMARY) == 0u) {
        light_marker();
        play_chime();
    }
    prior_actions = actions;
}

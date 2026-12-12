/* These C99 array examples compile unchanged with cc8b, GCC,
 * or Clang. The color and tone tables use synthetic test values.
 * Tables and persistent state live outside the compiler's zero-page scratch. */
#include <stdint.h>

static const uint8_t tile_colors[16] = {
    0, 1, 3, 7, 15, 14, 12, 8, 2, 6, 10, 13, 5, 9, 11, 4
};

/* Word entries deliberately exercise both bytes of each table element. */
static const uint16_t tone_steps[8] = {
    0x0100u, 0x0180u, 0x0200u, 0x0300u,
    0x0400u, 0x0600u, 0x0800u, 0x0c00u
};

static uint16_t voice_phase[4];
static uint8_t voice_level[4] = {15, 12, 9, 6};

uint8_t tile_color(uint8_t tile)
{
    return tile_colors[tile & 15u];
}

uint16_t advance_voice(uint8_t voice, uint8_t note)
{
    uint8_t channel = (uint8_t)(voice & 3u);
    /* Unsigned word state wraps at the same point on 16-bit and host C. */
    voice_phase[channel] = voice_phase[channel] + tone_steps[note & 7u];
    return voice_phase[channel];
}

uint8_t set_voice_level(uint8_t voice, uint8_t level)
{
    uint8_t channel = (uint8_t)(voice & 3u);
    voice_level[channel] = (uint8_t)(level & 15u);
    return voice_level[channel];
}

uint16_t initial_tone(void)
{
    /* This constant table read folds into an immediate return. */
    return tone_steps[2];
}

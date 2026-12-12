/* Ordinary C99 loop examples. Data stays outside zero-page compiler scratch;
 * all counters and arithmetic have explicit byte or word storage widths. */
#include <stdint.h>

static uint8_t row[256];
static uint8_t spaced_tiles[192];

uint16_t fill_row(uint8_t count, uint8_t color)
{
    /* count==0 writes nothing. A byte counter reaches every permitted bound
     * without wrapping before the comparison terminates the loop. */
    for (uint8_t i = 0; i < count; i++) {
        row[i] = color;
    }
    return count;
}

uint16_t fill_spaced_tiles(uint8_t count)
{
    /*@ assume(count <= 64u); @*/
    uint16_t i;
    for (i = 0u; i < count; i++) {
        /* A word induction variable permits replacing i*3 with an offset
         * that advances by three, with identical 16-bit wrapping rules. */
        spaced_tiles[i * 3u] = (uint8_t)i;
    }
    return i;
}

uint16_t accumulate_pitch(uint8_t count, uint16_t pitch)
{
    uint16_t result = 0u;
    for (uint8_t i = 0; i < count; i++) {
        /* Unsigned arithmetic is defined even on a zero-iteration path.
         * The unchanged pitch expression can therefore move outside. */
        result = result + (pitch * 3u + 7u);
    }
    return result;
}

uint8_t row_color(uint8_t index)
{
    return row[index];
}

uint8_t spaced_color(uint8_t index)
{
    /*@ assume(index < 192u); @*/
    return spaced_tiles[index];
}

/* Ordinary C99 source. The caller supplies these documented preconditions;
 * cc8b checks unproved assumptions when --debug-contracts is enabled. */
#include <stdint.h>

uint16_t triple_nibble(uint16_t value)
{
    /* The public interface stays word-sized. A result no larger than 45 lets
     * the compiler multiply one byte and return a zero high byte. */
    /*@ assume(value < 16u); @*/
    return value * 3u;
}

uint16_t add_levels(uint16_t left, uint16_t right)
{
    /*@ assume(left < 128u); @*/
    /*@ assume(right < 128u); @*/
    return left + right;
}

uint16_t distance_from_origin(uint16_t position)
{
    /* Even though the input needs a word, its distance fits in a byte. */
    /*@ assume(position >= 1000u && position < 1016u); @*/
    return position - 1000u;
}

uint16_t halve_level(uint16_t level)
{
    /* A right shift can become a byte operation only when its input also
     * fits. Shifting a wider value could bring high bits into the result. */
    /*@ assume(level < 256u); @*/
    return level >> 1;
}

uint16_t masked_triple(uint16_t flags)
{
    /* Ordinary masks also provide bounds; no annotation is needed here. */
    return (flags & 15u) * 3u;
}

uint16_t scale_level(uint16_t level, uint8_t shift)
{
    /* The largest possible result is 15 << 3, so a byte shift loop is enough.
     * An unconstrained C word shift must also allow counts from 8 through 15. */
    /*@ assume(level < 16u && shift < 4u); @*/
    return level << shift;
}

uint16_t full_sum(uint8_t left, uint8_t right)
{
    /* This sum may be 510. Its ninth bit must survive C integer promotion. */
    return left + right;
}

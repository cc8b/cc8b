/* Ordinary C99 examples of arithmetic selection inside control flow.
 * Every operation still runs at its original point; selecting a register
 * sequence does not move work across a branch or a checked assumption. */
#include <stdint.h>

uint16_t scaled_if(uint16_t value, uint8_t enabled)
{
    if (enabled) {
        /* The word product uses a constant-coefficient instruction chain. */
        return value * 3u;
    }
    return value;
}

uint16_t shifted_if(uint16_t value, uint8_t count, uint8_t enabled)
{
    if (enabled) {
        /* Debug builds check the count only on the path that uses it. */
        /*@ assume(count < 16u); @*/
        return value >> count;
    }
    return value;
}

uint16_t shared_scaled(uint16_t value, uint8_t enabled)
{
    uint16_t previous = value + 1u;
    if (enabled) {
        uint16_t scaled = previous * 28u;
        /* The original snapshot remains live after the selected product. */
        return scaled + (previous ^ 7u);
    }
    return previous;
}

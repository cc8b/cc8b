/* Ordinary C99 examples where the branch outcome supplies a carry fact.
 * Carry is not part of the C interface and is unknown at routine entry. */
#include <stdint.h>

uint8_t add_below(uint8_t value, uint8_t limit, uint8_t increment)
{
    if (value < limit) {
        /* The unsigned comparison's taken path already has carry clear. */
        return value + increment;
    }
    return value;
}

uint8_t subtract_at_least(uint8_t value, uint8_t limit, uint8_t decrement)
{
    if (value >= limit) {
        /* The corresponding path already has carry set for subtraction. */
        return value - decrement;
    }
    return value;
}

uint16_t accumulate(uint8_t count, uint16_t increment)
{
    uint16_t result = 0u;
    for (uint8_t i = 0; i < count; i++) {
        /* The word sum wraps modulo 65536. Its implementation must retain
         * carry from the low byte into the high byte of each addition. */
        result = result + increment;
    }
    return result;
}

#include <stdint.h>
#include <eightbit_contracts.h>

/* Select this function as the entry root to see the entire cost of
 * division, including the shared helper. Checking the range lets cc8b
 * replace signed word division with unsigned byte division.
 * Try removing just the ASSERT. The proof should fail. */
uint8_t tens(int16_t x) {
    EIGHTBIT_ASSERT(x >= 0 && x < 100);
    uint8_t digit = x / 10;
    EIGHTBIT_PROVE(digit < 10u);
    return digit;
}

#include <stdint.h>

/* cc8b-profile
"6502":
  - "distance"
  - "entry"
"65816":
  - "distance"
  - "entry"
*/

static uint8_t distance(uint8_t x) {
    return x >= 128u ? (uint8_t)(0u - x) : x;
}

uint8_t entry(uint8_t n, uint8_t x) {
    uint8_t v = distance(x);
    while (n) {
        v = distance((uint8_t)(v + n));
        v ^= distance(n);
        --n;
    }
    return v;
}

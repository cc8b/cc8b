#include <stdint.h>

/* cc8b-profile
"6502":
  - "fold"
  - "mix"
"65816":
  - "fold"
  - "mix"
*/

volatile uint8_t samples[3];

static uint8_t fold(uint8_t n) {
    return (n & 0x80u) ? (uint8_t)~n : n;
}

uint8_t mix(uint8_t key) {
    uint8_t a = fold((uint8_t)(samples[0] ^ key));
    uint8_t b = fold(samples[1]);
    samples[2] = a;
    return (uint8_t)(b - a);
}

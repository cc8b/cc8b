#include <stdint.h>

static uint8_t fold(uint8_t x) {
    return (x & 128u) ? (uint8_t)~x : x;
}

uint8_t entry(uint8_t n, uint8_t x) {
    uint8_t v = fold(x);
    while (n) {
        v = fold((uint8_t)(v + n));
        --n;
    }
    return v;
}

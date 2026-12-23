#include <stdint.h>

/* Events, a code-to-bin map, 256 bins and the number of occupied bins. */
uint8_t samples[513];

void increment(uint8_t value) {
    uint8_t i = samples[value];
    uint8_t old = samples[256u + i];
    samples[256u + i] = old + 1u;
    if (!old) ++samples[512];
}

void scan(uint8_t key) {
    uint8_t n = 128;
    while (n) {
        --n;
        uint8_t value = samples[n];
        if (value == key) return;
        if (value & 128u) increment(value);
    }
}

uint8_t tally(uint8_t key) {
    scan(key);
    return samples[512];
}

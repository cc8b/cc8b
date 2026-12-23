#include <stdint.h>

/* Write across a page boundary. The byte after the output stays untouched. */
uint8_t samples[289];

uint8_t quantize(uint8_t pivot) {
    uint8_t n = 64;
    while (n) {
        --n;
        samples[224u + n] = samples[n] < pivot ? 3u : 7u;
    }
    return samples[288];
}

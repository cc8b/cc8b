#include <stdint.h>

uint8_t samples[320];

uint8_t adjust(uint8_t amount) {
    uint8_t n = 64;
    while (n) {
        --n;
        samples[192u + n] = samples[n];
        uint8_t value = samples[64u + n];
        if (samples[128u + n] & 0x80u) ++value;
        samples[256u + n] = value ^ amount;
    }
    return samples[319];
}

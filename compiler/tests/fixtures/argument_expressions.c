#include <stdint.h>

uint8_t rows[512];

static uint8_t blend(const uint8_t *p, uint8_t x, uint16_t word, uint8_t y) {
    uint8_t a = p[0];
    uint8_t b = p[4];
    if (x & 1u) return (uint8_t)((a + b) ^ (word >> 8) ^ y);
    return (uint8_t)(a - b + word - x);
}

uint8_t sample(uint8_t tag) {
    return blend(rows + 251u + tag, (uint8_t)(tag ^ 0x73u),
                 (uint16_t)(0x203u - tag), (uint8_t)(tag + 19u));
}

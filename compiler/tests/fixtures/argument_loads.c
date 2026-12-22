#include <stdint.h>

uint8_t rows[512];

static uint8_t blend(uint8_t tag, uint8_t x, uint8_t y, uint8_t u, uint8_t v) {
    if (tag & 1u) return (uint8_t)(x - y + u - v);
    return (uint8_t)(x + y + u + v);
}

static uint8_t sample(const uint8_t *p, uint8_t tag) {
    return blend(tag, p[1], p[2], p[5], p[6]);
}

uint8_t entry(uint8_t tag) {
    if (tag & 2u) return sample(rows + 249, tag);
    if (tag & 4u) return sample(rows + 253, tag);
    return sample(rows + 500, tag);
}

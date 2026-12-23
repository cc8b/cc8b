#include <stdint.h>

volatile uint8_t samples[8];

uint8_t masks(uint8_t x) {
    uint8_t y = samples[0];
    uint8_t tag = (uint8_t)((y + 4u) >> 3);
    uint16_t bits = ((uint16_t)x << 2) | tag;
    samples[0] = (uint8_t)bits;
    samples[1] = (uint8_t)(bits >> 8);
    bits = (uint16_t)y ^ ((uint16_t)x << 3);
    samples[2] = (uint8_t)bits;
    samples[3] = (uint8_t)(bits >> 8);
    bits = ((uint16_t)x << 1) & y;
    samples[4] = (uint8_t)bits;
    samples[5] = (uint8_t)(bits >> 8);
    bits = ((uint16_t)x << 8) ^ (uint16_t)(int8_t)y;
    samples[6] = (uint8_t)bits;
    samples[7] = (uint8_t)(bits >> 8);
    return y;
}

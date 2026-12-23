#include <stdint.h>

volatile uint8_t samples[14];

uint8_t rounding(uint8_t x) {
    samples[0] = (uint8_t)((x + 1u) >> 1);
    samples[1] = (uint8_t)((x + 2u) >> 2);
    samples[2] = (uint8_t)((4u + x) >> 3);
    samples[3] = (uint8_t)((x + 8u) >> 4);
    samples[4] = (uint8_t)((x + 16u) >> 5);
    samples[5] = (uint8_t)((x + 32u) >> 6);
    samples[6] = (uint8_t)((x + 64u) >> 7);
    samples[7] = (uint8_t)((x + 128u) >> 8);
    samples[8] = (uint8_t)((uint8_t)(x + 4u) >> 3);
    samples[9] = (uint8_t)((x + 5u) >> 3);
    samples[10] = (uint8_t)((x + 4) >> 3);
    samples[11] = (uint8_t)(((int8_t)x + 4) >> 3);
    uint16_t sum = (uint16_t)(x + 16u);
    samples[12] = (uint8_t)(sum >> 5);
    samples[13] = (uint8_t)(sum >> 8);
    return (uint8_t)((samples[x & 7u] + 4u) >> 3);
}

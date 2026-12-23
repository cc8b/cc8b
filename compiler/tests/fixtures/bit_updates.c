#include <stdint.h>

uint8_t samples[8];

uint8_t compare_bits(uint8_t threshold) {
    uint8_t bits = 0;
    uint8_t i;
    for (i = 0; i < 8u; ++i) {
        uint8_t bit = samples[i] >= threshold;
        bits = (uint8_t)((bits << 1) | bit);
    }
    return bits;
}

/* A private accumulator, distinct from the final return byte. */
uint8_t below_bits(uint8_t threshold) {
    uint8_t bits = 0;
    uint8_t i;
    for (i = 0; i < 8u; ++i) {
        uint8_t bit = samples[i] >= threshold;
        bits = (uint8_t)((bits << 1) ^ bit);
    }
    return (uint8_t)~bits;
}

uint8_t lane;
uint16_t pair;
uint32_t block;
int8_t sign;

void shift_left(void) {
    lane <<= 1;
    pair <<= 1;
    block <<= 1;
}

void shift_right(void) {
    lane >>= 1;
    pair >>= 1;
    block >>= 1;
    sign >>= 1;
}

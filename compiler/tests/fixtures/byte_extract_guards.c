#include <stdint.h>

uint8_t sample(volatile uint32_t *p, uint16_t mask) {
    return (uint8_t)(*p >> 11) ^ (uint8_t)mask;
}

uint16_t observed(uint16_t x, uint16_t y) {
    uint16_t word = x >> 4;
    uint8_t low = (uint8_t)word;
    return word + low + (_Bool)(y >> 4);
}

uint8_t sign_fill(int16_t x, uint16_t y) {
    return (uint8_t)(x >> 11) ^ (uint8_t)y;
}

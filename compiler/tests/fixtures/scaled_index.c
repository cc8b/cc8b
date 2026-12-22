#include <stdint.h>

uint16_t pairs(uint8_t index, uint8_t base) {
    return base + 2u * index;
}

uint16_t quads(uint8_t index, uint8_t base) {
    if (index >= 128u) return 0u;
    return index * 4u + base;
}

uint16_t sixes(uint8_t index, uint8_t base) {
    if (index > 85u) return 0u;
    return base + 6u * index;
}

/* The last step here is an add. An earlier shift can carry. */
uint16_t sevens(uint8_t index, uint8_t base) {
    if (index > 73u) return 0u;
    return index * 7u + base;
}

/* 128 * 4 needs a tenth bit. */
uint16_t wider(uint8_t index, uint8_t base) {
    if (index > 128u) return 0u;
    return base + 4u * index;
}

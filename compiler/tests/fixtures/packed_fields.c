#include <stdint.h>

/* A 16 by 64 grid. The row contributes no low bits. */
uint16_t cell(uint8_t row, uint8_t column) {
    uint16_t major = (uint16_t)(row & 0xf0u) << 2;
    uint16_t index = major + (column >> 2);
    /*@ prove(index < 1024u); @*/
    return index;
}

uint16_t slot(uint8_t block, uint8_t item) {
    return (item & 7u) + 8u * block;
}

/* Bit 3 of the offset can overlap the block on one incoming path. */
uint16_t overlap(uint8_t block, uint8_t item) {
    uint8_t offset = item & 7u;
    if (block & 1u) offset = item & 15u;
    return 8u * block + offset;
}

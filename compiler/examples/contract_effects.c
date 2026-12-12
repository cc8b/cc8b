#include <stdint.h>

/* A 240-pixel viewport uses 30 of the map's 32 tile columns.
 * The caller already clipped x to the viewport. Compare the listing
 * without contracts to see the cost of the general 256-pixel clamp. */
uint8_t tile_column(int16_t x) {
    /*@ assume(x >= 0 && x < 240); @*/
    if (x < 0) x = 0;
    if (x > 255) x = 255;
    uint8_t column = (uint8_t)(x >> 3);
    /*@ prove(column < 30u); @*/
    return column;
}

/* This entry checks its input at runtime. Removing the assertion
 * changes what happens on invalid input. Try x = 240 on paper. */
uint8_t checked_column(int16_t x) {
    /*@ assert(x >= 0 && x < 240); @*/
    if (x < 0) x = 0;
    if (x > 255) x = 255;
    uint8_t column = (uint8_t)(x >> 3);
    /*@ prove(column < 30u); @*/
    return column;
}

/* Here the mask establishes the fact. A proof needs no runtime test. */
uint8_t wrapped_column(uint8_t x) {
    uint8_t column = x & 31u;
    /*@ prove(column < 32u); @*/
    return column;
}

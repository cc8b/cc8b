#include <stdint.h>

/* Byte and word arithmetic in ordinary C99.
 * These examples also compile with cc -c byte_kernels.c.
 */

uint8_t next_animation(uint8_t phase) {
    return (phase + 1) & 3;
}

uint8_t reverse_direction(uint8_t direction) {
    return direction ^ 2;
}

/* The sum must keep its carry: narrowing before the shift changes 200+200. */
uint8_t average(uint8_t left, uint8_t right) {
    return (left + right) >> 1;
}

uint16_t tile_index(uint8_t row, uint8_t column) {
    return (uint16_t)row * 28u + column;
}

/* Unsigned word wrap is intentional and well defined. */
uint16_t phase_step(uint16_t phase, uint16_t increment) {
    return phase + increment;
}

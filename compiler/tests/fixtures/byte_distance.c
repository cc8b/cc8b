#include <stdint.h>

uint8_t difference(uint8_t a, uint8_t b) {
    return a < b ? b - a : a - b;
}

uint8_t reverse(uint8_t a, uint8_t b) {
    if (a >= b) return a - b;
    return b - a;
}

uint8_t within(uint8_t a, uint8_t b) {
    uint8_t distance;
    if (a < b) distance = b - a;
    else distance = a - b;
    return distance < 10u;
}

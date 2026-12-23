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

uint8_t excess(uint8_t a, uint8_t b) {
    return a < b ? 0u : (uint8_t)(a - b);
}

uint8_t shortfall(uint8_t a, uint8_t b) {
    return b > a ? (uint8_t)(b - a) : 0u;
}

uint8_t headroom(uint8_t a, uint8_t b) {
    uint8_t remaining = a > 127u ? 0u : (uint8_t)(127u - a);
    return remaining | b;
}

uint8_t above(uint8_t a, uint8_t b) {
    uint8_t delta = a > 192u ? (uint8_t)(a - 192u) : 0u;
    return delta ^ b;
}

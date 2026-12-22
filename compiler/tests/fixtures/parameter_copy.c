#include <stdint.h>
uint8_t stream[512];
static uint8_t transfer(const uint8_t *src) {
    uint8_t i;
    for (i = 0; i < 48u; ++i) stream[193u + i] = src[i];
    return i;
}
uint8_t move_bytes(uint8_t start) { return transfer(&stream[start]); }

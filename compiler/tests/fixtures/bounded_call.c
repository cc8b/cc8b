#include <stdint.h>

uint8_t table[33];

static void update(void) {
    table[(uint8_t)(table[0] & 31u)] = 17;
}

static void relay(void) {
    update();
}

uint8_t entry(uint8_t x) {
    uint8_t saved = (uint8_t)(x ^ 0x42u);
    relay();
    table[32] = saved;
    return table[0];
}

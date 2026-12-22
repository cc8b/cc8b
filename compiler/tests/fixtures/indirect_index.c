#include <stdint.h>

uint16_t samples[260];

static void tint(uint8_t *row, uint8_t shade) {
    uint8_t i;
    for (i = 0; i < 240u; i += 5u) row[i] += shade;
}

static void change(uint16_t *p, uint8_t index) {
    p[index & 127u] += 0x8101u;
}

uint8_t adjust_samples(uint8_t shade) {
    tint((uint8_t *)samples + 149u, shade);
    tint((uint8_t *)samples + 249u, (uint8_t)(shade ^ 0x5au));
    change(samples + 119u, shade);
    change(samples + 11u, (uint8_t)(shade ^ 0x31u));
    return ((uint8_t *)samples)[254];
}

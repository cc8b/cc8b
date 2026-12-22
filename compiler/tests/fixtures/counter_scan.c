#include <stdint.h>

uint8_t rows[512];

/* Advance over both active and skipped records. The tag wraps at index 7. */
uint8_t scan(uint8_t seed) {
    uint8_t i;
    const uint8_t *p = rows + 247;
    for (i = 0; i < 10u; ++i) {
        if (*p & 1u) seed ^= (uint8_t)(i + 249u);
        p += 21;
    }
    return seed;
}

static uint8_t match(uint8_t key, uint8_t kind, uint8_t index) {
    if (key == index) return kind;
    if ((key & 8u) != 0u) return (uint8_t)(index + key + kind);
    if ((key & 32u) != 0u) return (uint8_t)((key - index) ^ kind);
    if (kind & 1u) return (uint8_t)((index + kind) ^ key);
    return (uint8_t)((index ^ key) + kind);
}

static uint8_t locate(uint8_t key) {
    if (key < 3u) return match(key, 3, 255);
    if (key == 5u) return match(key, 9, 2);
    if (key == 6u) return match(key, 12, 1);
    uint8_t i;
    const uint8_t *p = rows + 247;
    for (i = 0; i < 10u; ++i) {
        if (*p & 1u) return match(key, 2, i);
        p += 21;
    }
    return 0;
}

uint8_t first(uint8_t key) {
    return locate(key);
}

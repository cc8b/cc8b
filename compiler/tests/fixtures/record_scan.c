#include <stdint.h>

#ifndef ROW_BYTES
#define ROW_BYTES 23
#endif

typedef struct {
    uint8_t active, data[ROW_BYTES - 2], key;
} Row;

Row rows[16];

uint16_t scan(uint8_t stop, uint8_t value) {
    uint8_t i;
    for (i = 0; i < 16u; ++i) {
        Row *p = &rows[i];
        if (p->active != 1u) continue;
        if (p->key == stop) break;
        value ^= p->data[ROW_BYTES - 8];
    }
    return ((uint16_t)i << 8) | value;
}

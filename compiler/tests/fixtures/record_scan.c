#include <stdint.h>

typedef struct {
    uint8_t active, data[21], key;
} Row;

Row rows[16];

uint16_t scan(uint8_t stop, uint8_t value) {
    uint8_t i;
    for (i = 0; i < 16u; ++i) {
        Row *p = &rows[i];
        if (p->active != 1u) continue;
        if (p->key == stop) break;
        value ^= p->data[15];
    }
    return ((uint16_t)i << 8) | value;
}

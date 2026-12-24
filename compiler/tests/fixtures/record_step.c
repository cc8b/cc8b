#include <stdint.h>

typedef struct {
    uint8_t first, gap[19], last;
} Row;

Row rows[13];

uint8_t place(uint8_t seed) {
    uint8_t i;
    for (i = 0; i < 13; ++i) {
        rows[i].first = seed + i;
        rows[i].last = i - seed;
    }
    return i;
}

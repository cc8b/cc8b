#include <stdint.h>

uint8_t samples[17 * 16];

uint8_t transform(uint8_t stop) {
    uint8_t i;
    for (i = 0; i < 17u; ++i) {
        uint8_t *row = samples + ((uint16_t)i << 4);
        uint8_t j;
        if (i == stop) break;
        for (j = 0; j < 16u; ++j) {
            uint8_t value = row[j];
            if (!value) continue;
            row[j] = value ^ i;
        }
    }
    return i;
}

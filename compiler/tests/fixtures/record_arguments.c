#include <stdint.h>

/* A 255-byte interval of record starts. The last field sits 271 bytes
 * beyond the first record, and the table can cross two page boundaries. */
typedef struct {
    uint8_t valid, left, padding[14], right;
} record_t;
struct {
    uint8_t header[251];
    record_t records[16];
} samples;

static uint8_t select_value(const record_t *p, uint8_t mask) {
    uint8_t left = p->left;
    if (left & mask) return p->right;
    return (uint8_t)(left ^ mask);
}

static uint8_t update(record_t *p, uint8_t mask) {
    uint8_t left = p->left;
    uint8_t right = p->right;
    p->left = (uint8_t)(right + mask);
    p->right = (uint8_t)(left - mask);
    return select_value(p, mask);
}

uint8_t scan(uint8_t mask) {
    uint8_t sum = 0;
    for (uint8_t i = 0; i < 16u; ++i) {
        record_t *p = &samples.records[i];
        if (!p->valid) continue;
        if (i & 1u) sum ^= update(p, mask);
        else sum ^= select_value(p, mask);
    }
    return sum;
}

/* Same walk with a source-level pointer. The last observable distance is
 * 255, but the final increment takes the pointer 272 bytes from its seed. */
uint8_t step(uint8_t mask) {
    uint8_t sum = 0;
    record_t *p = samples.records;
    for (uint8_t i = 0; i < 16u; ++p, ++i) {
        if (!p->valid) continue;
        if (i & 1u) sum ^= update(p, mask);
        else sum ^= select_value(p, mask);
    }
    return sum;
}

#include <stdint.h>

/* A two-sided range check rejects most samples before needing the tag. */
uint8_t packets[512];

static uint8_t within(uint8_t tag, uint8_t high, uint8_t sample, uint8_t low) {
    if (sample < low) return 0;
    if (sample > high) return 0;
    return (uint8_t)(tag + sample - low);
}

static uint8_t decode(const uint8_t *p) {
    return within(p[1], p[8], p[3], p[5]);
}

uint8_t read_packet(uint8_t index) {
    return decode(packets + index);
}

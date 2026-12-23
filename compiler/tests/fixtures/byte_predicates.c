#include <stdint.h>

volatile uint8_t samples[12];

uint8_t classify(uint8_t raw) {
    uint8_t peer = samples[0];
    uint8_t lane = raw & 3u;
    samples[1] = lane >= 2u;
    samples[2] = 1u >= lane;
    samples[3] = (peer & 7u) > 3u;
    samples[4] = (raw & 15u) < 8u;
    samples[5] = peer == raw;
    samples[6] = !peer;
    samples[7] = (int8_t)raw >= 2;
    /* Three must not pass the equality test before the guard. */
    samples[8] = lane == 2u;
    if (lane > 2u) return 9u;
    samples[9] = 2u == lane;
    samples[10] = lane != 2u;
    samples[11] = raw == 255u;
    return lane == 2u;
}

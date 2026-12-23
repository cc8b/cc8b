#include <stdint.h>

volatile uint8_t samples[2];

static uint8_t scale(uint8_t reading) {
    samples[1] = reading;
    if (reading >= 192u) return (uint8_t)(reading - 192u);
    return reading;
}

uint8_t classify(uint8_t key) {
    uint8_t a = scale(samples[0]);
    if (a >= ((key & 1u) ? 120u : 70u)) return 0u;
    uint8_t b = scale(key);
    if (b >= 130u) return 1u;
    if (a + b > ((key & 2u) ? 171u : 77u)) return 2u;
    return 3u;
}

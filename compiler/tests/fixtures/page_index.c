#include <stdint.h>

uint8_t buffer[1024];

uint8_t move_byte(uint8_t key) {
    uint16_t n = (uint16_t)key * 3u;
    uint8_t value = buffer[n + 253u];
    buffer[n + 11u] = value ^ key;
    return value;
}

uint8_t transform(uint8_t key) {
    uint16_t n = (uint16_t)key * 3u + 251u;
    uint8_t sample = buffer[n];
    buffer[n + 1u] = (uint8_t)(sample + key);
    buffer[n + 2u] = (uint8_t)(sample - key);
    buffer[n + 3u] = sample & key;
    buffer[n + 4u] = sample | key;
    buffer[n + 5u] = sample ^ key;
    buffer[n + 6u] = (uint8_t)~sample;
    buffer[n] = (uint8_t)-sample;
    return sample;
}

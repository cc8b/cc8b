#include <cc8b.h>

volatile uint8_t trace[4];

static uint8_t mix(uint16_t seed, uint8_t left, uint8_t right)
{
    trace[2] = left;
    trace[3] = right;
    return (uint8_t)((seed + left) ^ (seed >> 8) ^ right);
}

uint8_t entry(uint8_t tag)
{
    uint8_t a = trace[0];
    uint8_t b = trace[1];
    uint8_t value = mix(0x01ffu, tag, a);
    value = mix(0x72abu, b, value);
    return mix((uint16_t)(0x3400u + tag), value, mix(0x89cdu, a, b));
}

/* Keeping this second root leaves 16 bytes after alignment for both frames. */
CC8B_HOT uint8_t events[136];

uint8_t poll(void)
{
    return events[135];
}

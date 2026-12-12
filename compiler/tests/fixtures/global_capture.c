#include <cc8b.h>

uint8_t captured_bytes[16];
uint32_t captured_global;

static void change_local(uint32_t *value)
{
    *value ^= 0x81fe7f01u;
}

static uint32_t capture_width(uint8_t *destination, uint32_t value, uint8_t mode)
{
    uint8_t byte = (uint8_t)value;
    uint16_t word = (uint16_t)value;
    uint32_t saved = value;
    switch (mode) {
    case 0u:
        destination[0] = byte;
        destination[1] = (uint8_t)(byte + 1u);
        return byte;
    case 1u:
        destination[0] = (uint8_t)word;
        destination[1] = (uint8_t)(word >> 8);
        destination[2] = (uint8_t)(word + 1u);
        return word;
    case 2u:
        destination[0] = (uint8_t)saved;
        destination[1] = (uint8_t)(saved >> 8);
        destination[2] = (uint8_t)(saved >> 16);
        destination[3] = (uint8_t)(saved >> 24);
        return saved;
    case 3u:
        destination[0] = (uint8_t)saved;
        value += 0x00010101u;
        destination[1] = (uint8_t)value;
        return saved ^ value;
    default:
        destination[0] = (uint8_t)saved;
        change_local(&value);
        destination[1] = (uint8_t)value;
        return saved ^ value;
    }
}

static uint32_t capture_global(uint8_t *destination)
{
    uint32_t saved = captured_global;
    destination[0] = 0x96u;
    destination[1] ^= 0x5au;
    return saved ^ captured_global;
}

uint32_t capture_entry(uint8_t mode, uint32_t value)
{
    captured_global = value;
    if (mode == 5u) return capture_global((uint8_t *)&captured_global);
    return capture_width(captured_bytes + 3u, value, mode);
}

#include <stdint.h>

uint8_t flow_join(uint8_t a, uint8_t b) {
    uint8_t value;
    if (a < b) value = 0x99u;
    else value = b;
    return (uint8_t)(value ^ 0x80u);
}

uint8_t flow_loop(uint8_t a, uint8_t count) {
    while (count != 0u) {
        a = (uint8_t)(a ^ 0x81u);
        --count;
    }
    return a;
}

uint8_t flow_flags(uint8_t a, uint8_t b) {
    uint8_t value;
    if (a < b) value = (uint8_t)(a + b);
    else value = (uint8_t)(a - b);
    return (uint8_t)((value == 0u ? 1u : 0u) |
                     ((value & 0x80u) != 0u ? 2u : 0u));
}

uint8_t flow_result(uint8_t a) {
    uint8_t result = (uint8_t)(a ^ 0x5au);
    return result;
}

uint8_t flow_volatile_cast(uint8_t a) {
    uint8_t value = a;
    volatile uint8_t *alias = &value;
    *alias = (uint8_t)(*alias ^ 0x81u);
    return value;
}

uint8_t flow_observe(volatile uint8_t *p, uint8_t a, uint8_t choose) {
    uint8_t first = *p;
    if (choose != 0u) *p = a;
    else *p = (uint8_t)(a ^ 0x81u);
    return (uint8_t)(first + *p);
}

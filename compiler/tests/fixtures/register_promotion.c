#include <stdint.h>

uint8_t promotion_up(uint8_t value, uint8_t count) {
    while (count != 0u) { ++value; --count; }
    return (uint8_t)(value ^ 0x5au);
}

uint8_t promotion_down(uint8_t value, uint8_t count) {
    while (count != 0u) { --value; --count; }
    return (uint8_t)(value ^ 0xa5u);
}

uint8_t promotion_wrap_up(uint8_t value, uint8_t stop) {
    do { ++value; } while (value != stop);
    return (uint8_t)(value ^ 0x5au);
}

uint8_t promotion_wrap_down(uint8_t value, uint8_t stop) {
    do { --value; } while (value != stop);
    return (uint8_t)(value ^ 0xa5u);
}

uint8_t promotion_break(uint8_t value, uint8_t count, uint8_t stop) {
    while (count != 0u) {
        ++value;
        if (value == stop) break;
        --count;
    }
    return (uint8_t)(value ^ count);
}

uint8_t promotion_diamond(uint8_t value, uint8_t step, uint8_t count) {
    while (count != 0u) {
        if ((count & 1u) != 0u) value = (uint8_t)(value + step);
        else value = (uint8_t)(value ^ 0x81u);
        --count;
    }
    return (uint8_t)(value ^ 0x42u);
}

uint8_t promotion_flags(uint8_t value, uint8_t count) {
    while (count != 0u) { --value; --count; }
    return (uint8_t)((value == 0u ? 1u : 0u) |
                     ((value & 0x80u) != 0u ? 2u : 0u));
}

uint8_t promotion_lifetimes(uint8_t value, uint8_t count) {
    uint8_t first = value;
    uint8_t second;
    uint8_t remaining;
    while (count != 0u) { ++first; --count; }
    second = (uint8_t)(first ^ 0x42u);
    remaining = value;
    while (remaining != 0u) { --second; --remaining; }
    return (uint8_t)(first ^ second);
}

static uint8_t promotion_step(uint8_t value) {
    if ((value & 1u) != 0u) return (uint8_t)(value ^ 0x81u);
    return (uint8_t)(value + 3u);
}

uint8_t promotion_calls(uint8_t value, uint8_t count) {
    while (count != 0u) {
        value = promotion_step(value);
        --count;
    }
    return (uint8_t)(value ^ 0x24u);
}

static void promotion_touch(uint8_t *p, uint8_t choose) {
    if ((choose & 1u) != 0u) *p = (uint8_t)(*p ^ 0x81u);
    else *p = (uint8_t)(*p + 1u);
}

uint8_t promotion_escape(uint8_t value, uint8_t count) {
    while (count != 0u) {
        promotion_touch(&value, count);
        --count;
    }
    return value;
}

uint8_t promotion_alias(uint8_t *p, uint8_t *q, uint8_t count) {
    uint8_t total = 0u;
    while (count != 0u) {
        uint8_t first = *p;
        *q = (uint8_t)(*q + 1u);
        total = (uint8_t)(total + first);
        --count;
    }
    return total;
}

uint8_t promotion_volatile(volatile uint8_t *p, volatile uint8_t *q, uint8_t count) {
    uint8_t total = 0u;
    while (count != 0u) {
        uint8_t first = *p;
        *q = (uint8_t)(*q + 1u);
        total = (uint8_t)(total + first);
        --count;
    }
    return total;
}

uint8_t promotion_volatile_local(uint8_t value, uint8_t count) {
    volatile uint8_t *p = &value;
    while (count != 0u) {
        *p = (uint8_t)(*p + 1u);
        --count;
    }
    return value;
}

uint8_t promotion_indexed(uint8_t start, uint8_t *p) {
    uint8_t index = 0u;
    uint8_t total = start;
    while (index != 6u) {
        total = (uint8_t)(total + p[index]);
        ++index;
    }
    return total;
}

/* A call/unknown read before the fresh local definition must not block the
 * later loop, but neither operation may be moved or lose its memory effects. */
uint8_t promotion_after_call(uint8_t value, uint8_t count) {
    uint8_t total = promotion_step(value);
    while (count != 0u) { ++total; --count; }
    return (uint8_t)(total ^ 0x5au);
}

uint8_t promotion_after_read(uint8_t *p, uint8_t count) {
    uint8_t total = *p;
    while (count != 0u) { --total; --count; }
    return (uint8_t)(total ^ 0xa5u);
}

/* The unknown access after a promoted write still needs canonical RAM even
 * if ordinary C no longer reads the local. Keep this case conservative. */
uint8_t promotion_before_call(uint8_t value, uint8_t count) {
    while (count != 0u) { ++value; --count; }
    return promotion_step(value);
}

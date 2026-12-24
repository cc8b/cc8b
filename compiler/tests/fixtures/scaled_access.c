#include <stdint.h>

/* Keeping this entry moves rows across page boundaries. */
uint8_t prefix[253];
uint8_t keep(void) { return prefix[0]; }

uint8_t rows[512];

/* Shift a byte through one of 32 rows. The base must survive each load
 * and remain independent of the index and the incoming and outgoing data. */
uint8_t insert_row(uint8_t value) {
    uint8_t *row = rows + ((uint16_t)(value & 31u) << 4);
    uint8_t i;
    for (i = 0; i < 16u; ++i) {
        uint8_t old = row[i];
        row[i] = value;
        value = old;
    }
    return value;
}

uint8_t distance(uint8_t sample) {
    uint8_t byte = (uint8_t)(sample - 19u);
    return byte & 128u ? (uint8_t)(0u - byte) : byte;
}

uint8_t toggle(uint8_t sample) {
    uint8_t byte = sample ^ 0x3cu;
    if (rows[0]) return byte ^ 0xa5u;
    return byte;
}

uint8_t channels(uint8_t sample) {
    uint8_t i = sample & 63u;
    uint8_t old = rows[i + 128u];
    rows[64u + i] = sample;
    rows[i + 192u] = old;
    rows[i] = sample;
    return old;
}

uint8_t wrapping(uint8_t i) {
    return rows[(uint8_t)(i + 64u)];
}

uint8_t mix(uint8_t i) {
    uint8_t a = rows[i];
    a -= rows[i ^ 1u];
    a ^= rows[i ^ 2u];
    a += rows[i ^ 4u];
    a |= rows[i ^ 8u];
    a &= rows[i ^ 16u];
    if (a == rows[i ^ 32u]) return 3;
    if (a < rows[i ^ 64u]) return 5;
    return a;
}

uint8_t cap_rows(uint8_t limit) {
    uint8_t n = 128;
    while (n) {
        --n;
        if (rows[n] > limit) rows[n] = limit;
    }
    return 0;
}

/* The observed build sequences both reads in separate statements. */
#ifdef OBSERVED_SEARCH
#define SEARCH_ROWS ((volatile uint8_t *)rows)
#else
#define SEARCH_ROWS rows
#endif

uint8_t match_row(uint8_t key) {
    uint8_t n = 64;
    while (n) {
        --n;
        uint8_t value = SEARCH_ROWS[n];
        if (value != SEARCH_ROWS[key]) continue;
        if (n != key) return n;
    }
    return 255;
}

uint8_t capture(uint8_t sample) {
    uint8_t n = 8;
    while (n) {
        --n;
        uint8_t input = ((volatile uint8_t *)rows)[0];
        sample ^= input;
        rows[n + 1u] = sample;
    }
    return sample;
}

uint8_t last_match(uint8_t sample) {
    uint8_t key = sample & 31u;
    uint8_t n = 32;
    while (n) {
        --n;
        uint8_t value = SEARCH_ROWS[n];
        if (value != SEARCH_ROWS[key]) continue;
        if (SEARCH_ROWS[64u + n]) return n + 1u;
    }
    return 0;
}

#undef SEARCH_ROWS

uint8_t replace(uint8_t i) {
    uint8_t *p = &rows[(uint16_t)(i & 127u) * 4u];
    uint8_t old = p[0];
    p[0] = i;
    p[1] = old;
    p[2] = i;
    p[3] = old;
    return old;
}

uint8_t pair(uint8_t i) {
    uint8_t *p = &rows[(uint16_t)(i & 63u) * 6u];
    uint8_t old = p[4];
    p[3] = i;
    return old;
}

uint8_t scatter(uint8_t i) {
    uint8_t *p = &rows[(uint16_t)(i & 31u) * 7u];
    uint8_t old = p[2];
    p[5] = old;
    p[0] = i;
    return old;
}

uint8_t gaps(uint8_t i) {
    uint8_t *p = &rows[(uint16_t)(i & 127u) * 4u];
    uint8_t old = p[0];
    p[3] = i;
    p[1] = old;
    p[2] = i;
    return old;
}

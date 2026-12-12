#include <cc8b.h>

uint8_t call_data[512], call_other[512];
uint32_t call_wide;
volatile uint8_t call_latch;

/* Branches retain these genuine call boundaries in optimized builds. The two
 * pointers deliberately overlap in several callers; no disjointness promise
 * is made or needed by the bounded-global call proof. */
static void call_leaf(uint8_t *p, uint8_t *q, uint8_t value)
{
    if (value == 0u) return;
    p[1] = value;
    q[2] = (uint8_t)(value + 1u);
    p[3] = (uint8_t)(p[1] + q[2]);
}

static void call_middle(uint8_t *p, uint8_t *q, uint8_t value)
{
    if (value == 0u) return;
    p[0] = value;
    call_leaf(p, q, value);
    p[4] = (uint8_t)(value ^ 0x81u);
    p[5] = (uint8_t)(p[0] + p[3]);
}

void call_entry(uint8_t mode, uint8_t value)
{
    switch (mode) {
    case 0u: call_middle(call_data + 248u, call_data + 248u, value); break;
    case 1u: call_middle(call_data + 248u, call_data + 249u, value); break;
    case 2u: call_middle(call_data + 255u, call_data + 254u, value); break;
    default: call_middle(call_data + 255u, call_other + 255u, value); break;
    }
}

static void call_replace(uint8_t **slot, uint8_t value)
{
    if ((value & 1u) != 0u) *slot = call_other + 255u;
    else *slot = call_data + 248u;
}

static uint8_t *call_choose(uint8_t value)
{
    if ((value & 1u) != 0u) return call_other + 255u;
    return call_data + 248u;
}

static void call_wide_store(uint32_t *p, uint32_t value)
{
    if ((value & 1u) != 0u) *p = value ^ 0x81fe7f01u;
    else *p = value + 0x00010101u;
}

static void call_volatile_store(uint8_t value)
{
    if (value == 0u) call_latch = 0xffu;
    else call_latch = value;
}

uint32_t call_adversarial(uint8_t mode, uint32_t value)
{
    uint8_t *p = call_data + 248u;
    uint8_t before, after;
    uint32_t saved;
    switch (mode) {
    case 0u:
        p[0] = (uint8_t)value;
        call_replace(&p, (uint8_t)value);
        p[1] = (uint8_t)(value >> 8);
        return (uint32_t)p[0] | ((uint32_t)p[1] << 8);
    case 1u:
        p = call_choose((uint8_t)value);
        p[3] = (uint8_t)value;
        call_leaf(p, p + 1u, (uint8_t)value);
        return p[5];
    case 2u:
        call_wide = value;
        saved = call_wide;
        call_wide_store(&call_wide, value);
        p[0] = (uint8_t)call_wide;
        return saved ^ call_wide;
    case 3u:
        saved = value;
        call_wide_store(&value, ~value);
        p[0] = (uint8_t)saved;
        p[1] = (uint8_t)value;
        return saved ^ value;
    default:
        before = call_latch;
        call_volatile_store((uint8_t)value);
        after = call_latch;
        call_latch = (uint8_t)(before ^ after);
        p[0] = after;
        return (uint32_t)before | ((uint32_t)after << 8);
    }
}

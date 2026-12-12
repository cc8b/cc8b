#include <cc8b.h>

uint8_t z_add8(uint8_t a, uint8_t b) { return (uint8_t)(a + b); }
uint8_t z_sub8(uint8_t a, uint8_t b) { return (uint8_t)(a - b); }
uint8_t z_logic8(uint8_t a, uint8_t b) { return (uint8_t)((a & b) ^ (a | b)); }
uint8_t z_bcd8(uint8_t a, uint8_t b) { return eb_bcd_add8(a, b); }
uint16_t z_product8(uint8_t a, uint8_t b) { return (uint16_t)((uint16_t)a * (uint16_t)b); }
uint8_t z_signed8(int8_t a, int8_t b)
{
    return (uint8_t)((a < b) | ((a <= b) << 1) | ((a > b) << 2) |
                     ((a >= b) << 3) | ((a == b) << 4) | ((a != b) << 5));
}
uint8_t z_div8(uint8_t a, uint8_t b) { return b == 0u ? 0u : (uint8_t)(a / b); }
uint8_t z_mod8(uint8_t a, uint8_t b) { return b == 0u ? 0u : (uint8_t)(a % b); }
uint16_t z_cast8(int8_t a) { return (uint16_t)(int16_t)a; }

uint16_t z_word(uint16_t a, uint16_t b, uint8_t op, uint8_t count)
{
    switch (op) {
    case 0u: return (uint16_t)(a + b);
    case 1u: return (uint16_t)(a - b);
    /* Explicit uint32_t product avoids the host's signed-int promotion. */
    case 2u: return (uint16_t)((uint32_t)a * b);
    case 3u: return b == 0u ? 0u : (uint16_t)(a / b);
    case 4u: return b == 0u ? 0u : (uint16_t)(a % b);
    case 5u: return (uint16_t)(a & b);
    case 6u: return (uint16_t)(a | b);
    case 7u: return (uint16_t)(a ^ b);
    case 8u: return (uint16_t)((uint32_t)a << (count & 15u));
    case 9u: return (uint16_t)(a >> (count & 15u));
    case 10u: return (uint16_t)((int16_t)a >> (count & 15u));
    case 11u: return (uint16_t)((uint16_t)(a << 7) | (a >> 9));
    case 12u: return eb_bcd_add16(a, b);
    case 13u: return (uint16_t)((a < b) | ((a <= b) << 1) | ((a > b) << 2) |
                              ((a >= b) << 3) | ((a == b) << 4) | ((a != b) << 5));
    case 14u: return (uint16_t)(((int16_t)a < (int16_t)b) |
                              (((int16_t)a <= (int16_t)b) << 1) |
                              (((int16_t)a > (int16_t)b) << 2) |
                              (((int16_t)a >= (int16_t)b) << 3));
    case 15u: return (uint16_t)(!a);
    default: return (uint16_t)(-a);
    }
}

uint32_t z_dword(uint32_t a, uint32_t b, uint8_t op, uint8_t count)
{
    switch (op) {
    case 0u: return a + b;
    case 1u: return a - b;
    case 2u: return a * b;
    case 3u: return b == 0UL ? 0UL : a / b;
    case 4u: return b == 0UL ? 0UL : a % b;
    case 5u: return a & b;
    case 6u: return a | b;
    case 7u: return a ^ b;
    case 8u: return a << (count & 31u);
    case 9u: return a >> (count & 31u);
    case 10u: return (uint32_t)((int32_t)a >> (count & 31u));
    case 11u: return (a << 13) | (a >> 19);
    case 12u: return eb_bcd_add24(a, b);
    case 13u: return eb_bcd_add32(a, b);
    case 14u: return (uint32_t)((a < b) | ((a <= b) << 1) | ((a > b) << 2) |
                              ((a >= b) << 3) | ((a == b) << 4) | ((a != b) << 5));
    case 15u: return (uint32_t)(((int32_t)a < (int32_t)b) |
                              (((int32_t)a <= (int32_t)b) << 1) |
                              (((int32_t)a > (int32_t)b) << 2) |
                              (((int32_t)a >= (int32_t)b) << 3));
    case 16u: return (uint32_t)(!a);
    default: return (uint32_t)(-a);
    }
}
int32_t z_signed_div(int32_t a, int32_t b) { return a / b; }
int32_t z_signed_mod(int32_t a, int32_t b) { return a % b; }
uint32_t z_signed_cast(int8_t a, int16_t b, uint8_t select)
{ return select != 0u ? (uint32_t)(int32_t)a : (uint32_t)(int32_t)b; }

/* A caller/callee must preserve snapshots even when the user pointers alias. */
typedef struct { uint8_t bytes[8]; } z_block_t;
typedef struct { uint8_t enabled:1; uint8_t mode:3; uint8_t count:4; } z_bits_t;
uint8_t z_memory[64];
uint8_t z_initial[4] = { 7u, 11u, 13u, 17u };
const uint8_t z_table[4] = { 19u, 23u, 29u, 31u };
uint8_t *z_relocated = z_initial + 1u;
static uint8_t z_mutate(uint8_t *p, uint8_t value)
{
    p[0] = (uint8_t)(p[0] + value);
    p[1] ^= 0x55u;
    return (uint8_t)(p[0] + p[1]);
}
static z_block_t z_transform(z_block_t value)
{ value.bytes[1] ^= 0x33u; value.bytes[6] += 9u; return value; }
uint16_t z_memory_probe(uint8_t *p, uint8_t *q, uint8_t count, uint8_t op)
{
    uint8_t i, a, b;
    z_block_t block;
    z_bits_t bits;
    switch (op) {
    case 0u:
        a = p[0]; q[0] = p[1]; return (uint16_t)((uint16_t)a + p[0]);
    case 1u:
        a = p[2]; b = z_mutate(q, count); return (uint16_t)((uint16_t)a + b + p[2]);
    case 2u:
        for (i = 0u; i < 8u; ++i) block.bytes[i] = p[i];
        block = z_transform(block);
        for (i = 0u; i < 8u; ++i) q[i] = block.bytes[i];
        return (uint16_t)((uint16_t)p[1] + q[6]);
    case 3u:
        for (i = 0u; i < count; ++i) q[i] = 0x7bu;
        return q[count];
    case 4u:
        a = *(volatile uint8_t *)p;
        *(volatile uint8_t *)q = (uint8_t)(a + 3u);
        b = *(volatile uint8_t *)p;
        return (uint16_t)((uint16_t)a + b);
    case 5u:
        bits.enabled = count; bits.mode = (uint8_t)(count >> 1);
        bits.count = (uint8_t)(count >> 4);
        return (uint16_t)(bits.enabled | (bits.mode << 1) | (bits.count << 4));
    case 6u:
        while (count != 0u) {
            if ((count & 1u) != 0u) p[0] = (uint8_t)(p[0] + q[0]);
            else q[0] = (uint8_t)(q[0] - 1u);
            --count;
        }
        return (uint16_t)((uint16_t)p[0] | ((uint16_t)q[0] << 8));
    case 7u:
        return (uint16_t)(z_initial[0] + *z_relocated + z_table[count & 3u]);
    default: return 0xffffu;
    }
}
uint8_t z_guard(uint8_t index)
{
    /*@ assert(index < 16u); @*/
    z_memory[index] = (uint8_t)(index + 1u);
    return z_memory[index];
}

/* An escaped field address must be loaded as an immediate, never dereferenced. */
typedef struct { uint8_t tag; uint8_t bytes[8]; } z_container_t;
z_container_t z_container = { 0xaau, { 1u, 2u, 3u, 4u, 5u, 6u, 7u, 8u } };
uint8_t *z_field_relocated = z_container.bytes + 3u;
uint8_t *z_field_address(uint8_t select)
{ return select != 0u ? z_container.bytes + 3u : z_memory + 3u; }
uint8_t z_address_worker(uint8_t *p, uint8_t increment)
{ *p = (uint8_t)(*p + increment); return *p; }
uint16_t z_global_address_probe(uint8_t increment, uint8_t select)
{
    uint8_t value = z_address_worker(z_field_address(select), increment);
    return (uint16_t)((uint16_t)value + *z_field_relocated);
}

uint32_t z_dword_access(uint32_t *p, uint32_t *q, uint32_t value)
{
    uint32_t old = *p;
    *q = value;
    return old ^ *p;
}

/* These suffixes deliberately resemble the emitter's former temporary names. */
volatile uint8_t status_value1;
void z_volatile_set(uint8_t value) { status_value1 = value; }
uint8_t z_volatile_get(void) { return status_value1; }
uint16_t z_volatile_probe(uint8_t value)
{
    uint8_t first;
    status_value1 = value;
    first = status_value1;
    status_value1 = (uint8_t)(first + 1u);
    return (uint16_t)((uint16_t)status_value1 + status_value1);
}

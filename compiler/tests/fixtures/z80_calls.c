#include <cc8b.h>

/* Branches retain real calls in the optimized C pipeline. */
static uint8_t private_byte(uint8_t value, uint8_t salt)
{
    if ((value & 1u) != 0u) return (uint8_t)((value ^ salt) + 3u);
    return (uint8_t)((uint8_t)(value + salt) ^ 0x55u);
}
static uint16_t private_word(uint16_t value, uint8_t salt)
{
    if ((value & 0x100u) != 0u) return (uint16_t)((uint16_t)(value + 0x1234u) ^ salt);
    return (uint16_t)((uint16_t)(value - 0x101u) + ((uint16_t)salt << 8));
}
static uint32_t private_dword(uint32_t value, uint16_t salt)
{
    if ((value & 1UL) != 0UL) return (value ^ ((uint32_t)salt << 16)) + 0x12345678UL;
    return ((value << 13) | (value >> 19)) ^ salt;
}
static uint32_t private_mix(uint8_t a, uint16_t b, uint32_t c)
{
    uint8_t first = private_byte(a, (uint8_t)b);
    uint16_t second = private_word(b, first);
    uint32_t third = private_dword(c, second);
    return third ^ ((uint32_t)second << 8) ^ first;
}
uint32_t z_call_mix(uint8_t a, uint16_t b, uint32_t c)
{
    uint32_t first = private_dword(c, b);
    uint8_t second = private_byte(a, (uint8_t)c);
    uint16_t third = private_word(b, second);
    uint32_t fourth = private_dword(c ^ first, third);
    uint32_t nested = private_mix(second, third, fourth);
    return first ^ fourth ^ nested ^ ((uint32_t)third << 8) ^ second;
}
uint16_t z_hand_nested(uint8_t a, uint8_t b)
{
    uint8_t first = private_byte(a, b);
    uint8_t second = private_byte(b, a);
    return (uint16_t)(((uint16_t)first << 8) | second);
}

/* The old return value remains live while the next call overwrites the
 * callee's result. A callee also receives a pointer into its caller's frame. */
static uint16_t private_mutate(uint16_t *address, uint8_t delta)
{
    uint16_t old = *address;
    if ((delta & 1u) != 0u) *address = (uint16_t)(old + delta + 1u);
    else *address = (uint16_t)(old ^ ((uint16_t)delta << 8));
    return old;
}
static uint16_t private_address(uint16_t value, uint8_t delta)
{
    uint16_t before = value;
    uint16_t result = private_mutate(&value, delta);
    return (uint16_t)((uint16_t)(before + result) ^ value);
}
uint32_t z_call_local_pointer(uint16_t value, uint8_t delta)
{
    uint16_t local = value;
    uint16_t first = private_mutate(&local, delta);
    uint16_t second = private_address(local, (uint8_t)(delta + 1u));
    uint16_t third = private_mutate(&local, (uint8_t)(delta + 2u));
    return ((uint32_t)(uint16_t)(first ^ second ^ third) << 16) | local;
}

/* Exported along with callers: external callers keep the memory ABI. */
uint16_t z_public_word(uint16_t a, uint8_t b)
{
    if ((b & 1u) != 0u) return (uint16_t)(a + (uint16_t)b);
    return (uint16_t)(a ^ ((uint16_t)b << 8));
}
uint32_t z_call_public(uint16_t a, uint8_t b)
{
    uint16_t first = z_public_word(a, b);
    uint16_t second = z_public_word((uint16_t)(a ^ 0x5aa5u), (uint8_t)(b + 1u));
    return ((uint32_t)first << 16) | second;
}

/* Volatile parameter initialization and each later access are observable. */
static uint16_t private_volatile(volatile uint16_t value, uint8_t step)
{
    uint16_t first = value;
    value = (uint16_t)(value + step);
    if ((step & 1u) != 0u) return (uint16_t)(first ^ value);
    return (uint16_t)(first + value);
}
static uint8_t private_unused_volatile(volatile uint8_t value, uint8_t choice)
{
    (void)sizeof(value);
    if (choice != 0u) return 1u;
    return 2u;
}
uint32_t z_call_volatile(uint16_t a, uint8_t b)
{
    uint16_t first = private_volatile(a, b);
    uint16_t second = private_volatile((uint16_t)(a ^ 0x5555u), (uint8_t)(b + 1u));
    uint8_t third = private_unused_volatile(b, (uint8_t)(a & 1u));
    return ((uint32_t)first << 16) | (uint16_t)(second ^ third);
}

static int8_t private_signed_byte(int8_t value)
{
    if (value < 0) return (int8_t)(value + 3);
    return (int8_t)(value - 5);
}
static int16_t private_signed_word(int16_t value, uint8_t count)
{
    if ((count & 1u) != 0u) return (int16_t)(value >> (count & 15u));
    return (int16_t)((uint16_t)value ^ 0x8a5au);
}
static uint32_t private_signed_dword(uint32_t value, int8_t byte)
{
    if (byte < 0) return (uint32_t)((int32_t)value >> 8) ^ (uint32_t)(int32_t)byte;
    return value ^ ((uint32_t)(uint8_t)byte << 24);
}
uint32_t z_call_signed(uint32_t a, int16_t b, int8_t c)
{
    int8_t first = private_signed_byte(c);
    int16_t second = private_signed_word(b, (uint8_t)first);
    uint32_t third = private_signed_dword(a, first);
    return third ^ ((uint32_t)(uint16_t)second << 8) ^ (uint32_t)(int32_t)first;
}

uint8_t call_memory[64];
static uint8_t private_capture(uint8_t captured, uint8_t *address)
{
    if ((*address & 1u) != 0u) *address = (uint8_t)(*address + 7u);
    else *address ^= 0x55u;
    return (uint8_t)(captured + *address);
}
uint16_t z_call_snapshot(uint8_t index)
{
    uint8_t first = call_memory[index & 31u];
    uint8_t second = private_capture(first, call_memory + (index & 31u));
    uint8_t third = private_capture(first, call_memory + (index & 31u));
    return (uint16_t)(((uint16_t)second << 8) | third);
}
uint16_t z_call_loop(uint8_t seed, uint16_t base, uint8_t count, uint8_t selector)
{
    uint8_t i, saved, value;
    uint8_t *p = call_memory + (selector & 7u);
    uint8_t *q;
    uint16_t sum = base;
    for (i = 0u; i < count; ++i) {
        saved = *p;
        if (((i ^ selector) & 1u) != 0u) value = private_byte(saved, seed);
        else value = private_byte(seed, saved);
        if ((value & 0x80u) != 0u) q = p + 1u;
        else q = p;
        *q = (uint8_t)(value + i);
        sum = (uint16_t)(sum + saved + *p);
        if ((i & 3u) == 2u) sum = private_word(sum, *q);
        ++p;
        if (p == call_memory + 32u) p = call_memory;
    }
    return (uint16_t)(sum ^ ((uint16_t)call_memory[selector & 31u] << 8));
}
uint32_t z_call_volatile_one(uint16_t a, uint8_t b)
{
    uint16_t first = private_volatile(a, b);
    uint16_t second = private_volatile((uint16_t)(a ^ 0x5555u), (uint8_t)(b + 1u));
    return ((uint32_t)first << 16) | second;
}
uint8_t z_call_volatile_unused(uint8_t value, uint8_t choice)
{ return private_unused_volatile(value, choice); }
static uint16_t private_tail_leaf(uint16_t *address, uint8_t delta)
{
    uint16_t before = *address;
    private_mutate(address, delta);
    return (uint16_t)(before ^ *address);
}
static uint16_t private_tail_pointer(uint16_t value, uint8_t delta)
{ return private_tail_leaf(&value, delta); }
uint16_t z_call_tail_pointer(uint16_t value, uint8_t delta)
{ return private_tail_pointer(value, delta); }

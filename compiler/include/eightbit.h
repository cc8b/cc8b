/* Portable C99 definitions of the compiler's 16-bit memory intrinsics.
 * The native compiler lowers calls directly; ordinary C compilers use these
 * inline functions. Addresses are offsets, not truncated host pointers.
 */
#ifndef EIGHTBIT_H
#define EIGHTBIT_H

#include <stdint.h>

/* The flat 16-bit platform ABI addresses hardware directly, with an immutable
 * zero base. Its C compiler must support integer-to-physical-pointer MMIO,
 * including address zero; this is a platform extension, not ISO C semantics.
 * Wider hosts share one backing array, defined in runtime/memory.c.
 * No translation unit gets a private copy and there is no mutable base pointer.
 */
#if defined(UINTPTR_MAX) && UINTPTR_MAX == UINT16_MAX
#define EIGHTBIT_DIRECT_MEMORY 1
#else
#define EIGHTBIT_DIRECT_MEMORY 0
extern volatile uint8_t eightbit_memory[65536UL];
#endif

/* Keep native pointers at their full CPU width. A hosted addrof argument must
 * point to a byte INSIDE the shared arena (not one-past or an unrelated object).
 * Subtracting the base before narrowing preserves all 65536 valid offsets.
 * On the flat 16-bit ABI, these conversions require no arithmetic at all.
 */
static inline volatile uint8_t *toptr(uint16_t address)
{
#if EIGHTBIT_DIRECT_MEMORY
    return (volatile uint8_t *)(uintptr_t)address;
#else
    return &eightbit_memory[address];
#endif
}

static inline uint16_t addrof(const volatile void *pointer)
{
#if EIGHTBIT_DIRECT_MEMORY
    return (uint16_t)(uintptr_t)pointer;
#else
    return (uint16_t)((const volatile uint8_t *)pointer - eightbit_memory);
#endif
}

static inline uint8_t peek(uint16_t address)
{
#if EIGHTBIT_DIRECT_MEMORY
    return *(volatile uint8_t *)(uintptr_t)address;
#else
    return eightbit_memory[address];
#endif
}

static inline void poke(uint16_t address, uint8_t value)
{
#if EIGHTBIT_DIRECT_MEMORY
    *(volatile uint8_t *)(uintptr_t)address = value;
#else
    eightbit_memory[address] = value;
#endif
}

/* unsigned char may inspect any object's representation in standard C. This
 * constant probe optimizes away, without requiring compiler-specific macros,
 * unaligned word loads, or an assumption about the host pointer/int width.
 */
static inline uint8_t eightbit_word_is_little_endian(void)
{
    const uint16_t one = 1;
    return ((const unsigned char *)&one)[0];
}

/* Each helper takes the BASE address of a word. It performs exactly one byte
 * access, selecting byte significance according to the CPU's native order.
 */
static inline uint8_t peekh(uint16_t address)
{
    return peek((uint16_t)(address + eightbit_word_is_little_endian()));
}

static inline uint8_t peekl(uint16_t address)
{
    return peek((uint16_t)(address + (eightbit_word_is_little_endian() ^ 1u)));
}

static inline void pokeh(uint16_t address, uint8_t value)
{
    poke((uint16_t)(address + eightbit_word_is_little_endian()), value);
}

static inline void pokel(uint16_t address, uint8_t value)
{
    poke((uint16_t)(address + (eightbit_word_is_little_endian() ^ 1u)), value);
}

/* Word transfers use native byte order and visit the base address first, then
 * the next 16-bit address (FFFF wraps to 0000). Two volatile byte accesses are
 * intentional: a word transfer is not atomic and may be unaligned.
 */
static inline uint16_t peekw(uint16_t address)
{
    const uint16_t first = peek(address);
    const uint16_t second = peek((uint16_t)(address + 1u));
    if (eightbit_word_is_little_endian()) {
        return (uint16_t)(first | (second << 8));
    }
    return (uint16_t)((first << 8) | second);
}

static inline void pokew(uint16_t address, uint16_t value)
{
    if (eightbit_word_is_little_endian()) {
        poke(address, (uint8_t)value);
        poke((uint16_t)(address + 1u), (uint8_t)(value >> 8));
    } else {
        poke(address, (uint8_t)(value >> 8));
        poke((uint16_t)(address + 1u), (uint8_t)value);
    }
}

#endif

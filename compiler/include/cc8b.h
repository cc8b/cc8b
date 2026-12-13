#ifndef CC8B_H
#define CC8B_H

/* cc8b compiler support. Ordinary C implementations keep the same source
 * usable with GCC and Clang; add compiler/include to their header search path.
 */
#include <stdint.h>

/* File-scope writable objects, either uninitialized or initialized to zero.
 * CC8B_HOT asks for fast storage when available. Ordinary RAM must work.
 * CC8B_BSS keeps bulk state in ordinary zero-filled RAM. CC8B_ZP is the
 * equivalent 6502-specific spelling for the optional hot placement.
 * These prefixes leave standard C types and pointer arithmetic unchanged.
 */
#ifdef __EIGHTBIT__
#define CC8B_HOT __cc8b_zp
#define CC8B_BSS __cc8b_bss
#else
#define CC8B_HOT
#define CC8B_BSS
#endif
#define CC8B_ZP CC8B_HOT

/* Access one byte of banked CPU memory. Ordinary C pointers stay near.
 * A bank is 64 KiB. The offset wraps within the selected bank.
 * On a host, supply eb_far_bank() for the banks your program uses.
 * Define CC8B_FAR_MAPPED for a target that selects a window in software.
 */
#if defined(__EIGHTBIT__) && !defined(CC8B_FAR_MAPPED)
uint8_t __cc8b_peek_far(uint8_t bank, uint16_t offset);
void __cc8b_poke_far(uint8_t bank, uint16_t offset, uint8_t value);
#define eb_peek_far __cc8b_peek_far
#define eb_poke_far __cc8b_poke_far
#else
volatile uint8_t *eb_far_bank(uint8_t bank);

static inline uint8_t eb_peek_far(uint8_t bank, uint16_t offset)
{
    return eb_far_bank(bank)[offset];
}

static inline void eb_poke_far(uint8_t bank, uint16_t offset, uint8_t value)
{
    eb_far_bank(bank)[offset] = value;
}
#endif

/* Packed-decimal addition, with no caller-visible carry or flag state.
 * Each byte follows Z80 ADD/ADC then DAA, even for nondecimal nibbles.
 * Valid BCD operands add modulo 100, 10000, 1000000 or 100000000.
 * The 24-bit form ignores the upper input byte and returns it as zero.
 * cc8b lowers these methods to native operations. Other C compilers use the
 * ordinary C fallbacks below without target-specific extensions.
 */

#ifdef __EIGHTBIT__
uint8_t __cc8b_bcd_add8(uint8_t left, uint8_t right);
uint16_t __cc8b_bcd_add16(uint16_t left, uint16_t right);
uint32_t __cc8b_bcd_add24(uint32_t left, uint32_t right);
uint32_t __cc8b_bcd_add32(uint32_t left, uint32_t right);
#define eb_bcd_add8 __cc8b_bcd_add8
#define eb_bcd_add16 __cc8b_bcd_add16
#define eb_bcd_add24 __cc8b_bcd_add24
#define eb_bcd_add32 __cc8b_bcd_add32
#else

/* Private byte step: low byte is the adjusted sum; bit eight is its carry.
 * Only the width-specific methods below pass carry between byte steps.
 */
static inline uint16_t eb_bcd_step(uint8_t left, uint8_t right, uint8_t incoming)
{
    uint16_t sum = (uint16_t)((uint16_t)left + right + incoming);
    uint8_t raw = (uint8_t)sum;
    uint8_t nibble_sum = (uint8_t)((left & 15u) + (right & 15u) + incoming);
    uint8_t correction = 0u;
    uint8_t carry = (uint8_t)(sum > 255u || raw > 0x99u);
    if (nibble_sum > 15u || (raw & 15u) > 9u) correction = 6u;
    if (carry != 0u) correction = (uint8_t)(correction + 0x60u);
    return (uint16_t)((uint16_t)(uint8_t)(raw + correction) |
                      ((uint16_t)carry << 8));
}

static inline uint8_t eb_bcd_add8(uint8_t left, uint8_t right)
{
    return (uint8_t)eb_bcd_step(left, right, 0u);
}

static inline uint16_t eb_bcd_add16(uint16_t left, uint16_t right)
{
    uint16_t low = eb_bcd_step((uint8_t)left, (uint8_t)right, 0u);
    uint16_t high = eb_bcd_step((uint8_t)(left >> 8), (uint8_t)(right >> 8),
                                (uint8_t)(low >> 8));
    return (uint16_t)((uint16_t)(uint8_t)low | ((uint16_t)(uint8_t)high << 8));
}

static inline uint32_t eb_bcd_add24(uint32_t left, uint32_t right)
{
    uint16_t low = eb_bcd_step((uint8_t)left, (uint8_t)right, 0u);
    uint16_t middle = eb_bcd_step((uint8_t)(left >> 8), (uint8_t)(right >> 8),
                                  (uint8_t)(low >> 8));
    uint16_t high = eb_bcd_step((uint8_t)(left >> 16), (uint8_t)(right >> 16),
                                (uint8_t)(middle >> 8));
    return (uint32_t)(uint8_t)low | ((uint32_t)(uint8_t)middle << 8) |
           ((uint32_t)(uint8_t)high << 16);
}

static inline uint32_t eb_bcd_add32(uint32_t left, uint32_t right)
{
    uint16_t a = eb_bcd_step((uint8_t)left, (uint8_t)right, 0u);
    uint16_t b = eb_bcd_step((uint8_t)(left >> 8), (uint8_t)(right >> 8),
                            (uint8_t)(a >> 8));
    uint16_t c = eb_bcd_step((uint8_t)(left >> 16), (uint8_t)(right >> 16),
                            (uint8_t)(b >> 8));
    uint16_t d = eb_bcd_step((uint8_t)(left >> 24), (uint8_t)(right >> 24),
                            (uint8_t)(c >> 8));
    return (uint32_t)(uint8_t)a | ((uint32_t)(uint8_t)b << 8) |
           ((uint32_t)(uint8_t)c << 16) | ((uint32_t)(uint8_t)d << 24);
}
#endif
#endif

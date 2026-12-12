#ifndef CC8B_VIDEO_H
#define CC8B_VIDEO_H

#include <stdint.h>

/* Upload consecutive bytes to video memory. Addresses are a 64 KiB bank
 * and a byte offset. A transfer must fit in one bank. Zero writes nothing.
 * The source is ordinary CPU memory. No alignment or C library is required.
 */
#if defined(__EIGHTBIT__) && defined(CC8B_VIDEO_X16)

/* The X16 adapter owns address generator 0, with ADDRSEL=0 and FX off.
 * Keep competing accesses out of the entire transfer. Valid banks are 0/1.
 * The compiler snapshots the arguments before touching any registers.
 */
void __cc8b_vram_copy(uint8_t bank, uint16_t offset, const uint8_t *src, uint8_t count);
void __cc8b_vram_fill(uint8_t bank, uint16_t offset, uint8_t value, uint8_t count);
#define eb_vram_copy __cc8b_vram_copy
#define eb_vram_fill __cc8b_vram_fill

#else

/* Supply this mapping in the adapter. It can return a host array, a
 * memory-mapped window or a window selected by the bank argument. */
volatile uint8_t *eb_vram_bank(uint8_t bank);

static inline void eb_vram_copy(uint8_t bank, uint16_t offset, const uint8_t *src, uint8_t count)
{
    uint8_t i;
    volatile uint8_t *dst;
    if (count == 0u) return;
    dst = eb_vram_bank(bank) + offset;
    for (i = 0u; i < count; ++i) dst[i] = src[i];
}

static inline void eb_vram_fill(uint8_t bank, uint16_t offset, uint8_t value, uint8_t count)
{
    uint8_t i;
    volatile uint8_t *dst;
    if (count == 0u) return;
    dst = eb_vram_bank(bank) + offset;
    for (i = 0u; i < count; ++i) dst[i] = value;
}

#endif
#endif

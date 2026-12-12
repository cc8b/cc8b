#include <stdint.h>

/* Independent word calculations make scheduling affect temporary storage.
 * This is ordinary C, with explicit unsigned operations under both C16 and
 * host integer models. The search may reorder calculations, never dependencies.
 *
 * cc8b --search size --search-budget 128 --seed 123 --stats \
 *   search_kernels.c search_kernels.asm
 */
uint16_t combine(uint16_t a, uint16_t b) {
    uint16_t p = a + 1u;
    uint16_t q = b + 2u;
    uint16_t r = a ^ 3u;
    uint16_t s = b ^ 4u;
    return (p + q) ^ (r + s);
}

/* Compile unchanged with ordinary C compilers. The input requirements below
 * are part of this API; cc8b can check them in debug builds. */
#include <stdint.h>

static const uint16_t patterns[300] = {0x1234u, 0x5555u, 0xaaaau, 0xffffu};

uint16_t trusted_pattern(uint16_t index)
{
    /* Programmer knowledge: callers use only the first 128 patterns.
     * No static proof is required for this assumption. */
    /*@ assume(index < 128u); @*/
    return patterns[index];
}

uint16_t masked_pattern(uint16_t index)
{
    uint16_t selected = index & 127u;
    /* This obligation is proved from the mask in every build. */
    /*@ prove(selected < 128u); @*/
    return patterns[selected];
}

uint16_t known_pattern(void)
{
    /* Inlining proves the caller's constant satisfies the assumption. */
    return trusted_pattern(3u);
}

uint8_t expand_flags(uint8_t flags)
{
    /* Known-zero bits can also guide arithmetic and address selection. */
    /*@ assume((flags & 0xf0u) == 0u); @*/
    return (uint8_t)(flags * 3u);
}

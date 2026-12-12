#include <stdint.h>

/* Ordinary C, restricted to implemented types and control flow.
 * --entry animate exports only the callback, inlining step and removing main
 * and unused_product. With no explicit entry, only main remains exported.
 */
uint8_t step(uint8_t phase) {
    return (phase + 1) & 3;
}

uint8_t animate(uint8_t phase, uint8_t frames) {
    uint8_t i;
    for (i = 0; i < frames; i++) {
        phase = step(phase);
    }
    return phase;
}

uint16_t unused_product(uint16_t a, uint16_t b) {
    /* Force unsigned arithmetic even on hosts where uint16_t promotes to int.
     * The low 16 bits are identical for any supported unsigned-int width. */
    return (uint16_t)((unsigned int)a * b);
}

int main(void) {
    return animate(1, 3);
}

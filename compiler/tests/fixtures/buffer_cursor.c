#include <stdint.h>
/* A second entry point keeps this object live for unaligned layouts. */
uint8_t prefix[237];
uint8_t first_byte(void) { return prefix[0]; }

uint8_t buffer[1024];
static void emit(uint16_t pos, uint8_t n, uint8_t v) {
    do {
        /*@ assume(pos < 1024u); @*/
        buffer[pos] = v;
        ++pos;
        if ((uint8_t)pos != 0u) {
            /*@ assume(pos < 1024u); @*/
            buffer[pos] = (uint8_t)~v;
        }
        pos += 5u;
        if (v & 1u) --pos;
        ++v;
    } while (--n);
}
void cursor_run(uint16_t pos, uint8_t n, uint8_t v) { emit(pos, n, v); }

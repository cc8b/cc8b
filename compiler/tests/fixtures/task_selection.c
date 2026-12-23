#include <stdint.h>
typedef struct { uint8_t flags, a, b, c, d, payload[8]; } Task;
Task tasks[16];
uint8_t request, tag;

static uint8_t valid(uint8_t a, uint8_t b, uint8_t c, uint8_t d) {
    if (a == tag || b == tag) return 1;
    if (c < request) return d > request;
    return a + d >= b;
}
static uint8_t select_task(void) {
    const Task *p = tasks;
    uint8_t i;
    for (i = 0; i < 16; ++p, ++i) {
        if (!(p->flags & 8)) continue;
        if (valid(p->a, p->b, p->c, p->d)) return i;
    }
    return 255;
}
uint8_t run(uint8_t i) { tag = i; return select_task(); }

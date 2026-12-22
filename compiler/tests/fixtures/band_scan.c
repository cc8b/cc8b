#include <stdint.h>

typedef struct {
    uint8_t flags, center, radius, target, margin;
} band_t;

band_t bands[12];
uint8_t sample, level, tolerance;

static uint8_t matches(const band_t *band) {
    uint8_t error, target = band->target;
    if (level < target) error = (uint8_t)(target - level);
    else error = (uint8_t)(level - target);
    if (error >= band->margin) return 0;

    uint8_t delta, center = band->center;
    if (sample < center) delta = (uint8_t)(center - sample);
    else delta = (uint8_t)(sample - center);
    return delta < (uint8_t)(tolerance + band->radius);
}

static uint8_t scan(uint8_t first) {
    const band_t *p = bands;
    uint8_t n = 0;
    for (uint8_t i = 0; i < 12; ++i, ++p) {
        if (!(p->flags & 4)) continue;
        if (!matches(p)) continue;
        if (first) return (uint8_t)(i + 17);
        ++n;
    }
    return n;
}

uint8_t find(uint8_t value) {
    sample = value;
    return scan(1);
}

uint8_t count(uint8_t value) {
    sample = value;
    return scan(0);
}

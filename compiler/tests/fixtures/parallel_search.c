#include <stdint.h>
typedef uint8_t u8;
struct { u8 key[21], x[21], y[21]; } data;
static u8 find(u8 key, u8 value) {
    for (u8 i = 0; i < 21; ++i) {
        if (data.key[i] != key) continue;
        if (data.x[i] == value || data.y[i] == value) return i;
    }
    return 21;
}
u8 result;
void run(u8 key, u8 value) { result = find(key, value); }

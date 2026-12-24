#include <stdint.h>

/* Five-byte records occupy precisely 255 bytes. The last match accesses
 * byte 254 even though the exit test compares against 255. */
uint8_t records[255];

uint8_t lookup(uint8_t key) {
    uint8_t i;
    for (i = 0; i < 255u; i += 5u) {
        if (records[i + 1u] == key) {
            records[i + 3u] = key;
            return records[i + 4u];
        }
    }
    return i;
}

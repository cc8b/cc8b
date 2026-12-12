#include <stdint.h>

uint8_t global_cells[4];
volatile uint8_t global_io;
const uint8_t global_rom[4] = {3u, 0x80u, 0xffu, 0u};

uint8_t globals_store(uint8_t value) {
    global_cells[0] = value;
    return global_cells[0];
}

uint8_t globals_cast_read(uint8_t value) {
    global_cells[0] = value;
    return *(volatile uint8_t *)&global_cells[0];
}

uint8_t globals_cast_write(uint8_t value) {
    *(volatile uint8_t *)&global_cells[0] = value;
    return global_cells[0];
}

uint8_t globals_mixed(uint8_t value) {
    global_cells[0] = value;
    global_io = value;
    return global_cells[0];
}

uint8_t globals_alias(uint8_t value, uint8_t *p) {
    global_cells[0] = value;
    *p = (uint8_t)(value ^ 0x81u);
    return global_cells[0];
}

uint8_t globals_volatile_alias(uint8_t value, volatile uint8_t *p) {
    global_cells[0] = value;
    *p = (uint8_t)(value ^ 0x81u);
    return *(volatile uint8_t *)&global_cells[0];
}

uint8_t globals_diamond(uint8_t value, uint8_t choose) {
    if ((choose & 1u) != 0u) global_cells[0] = value;
    else global_cells[0] = (uint8_t)(value ^ 0x80u);
    return global_cells[0];
}

uint8_t globals_loop(uint8_t value, uint8_t count) {
    global_cells[0] = value;
    while (count != 0u) {
        global_cells[0] = (uint8_t)(global_cells[0] + 1u);
        --count;
    }
    return global_cells[0];
}

uint8_t globals_readonly(uint8_t choose) {
    return global_rom[(uint8_t)(choose & 3u)];
}

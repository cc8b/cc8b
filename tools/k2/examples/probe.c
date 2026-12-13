/* cc8b native smoke test for the Wildbits/K2 MMU machine.
 * Text, palette and glyphs are initialized here. No firmware calls. */
#include <stdint.h>
#include <cc8b.h>
#define REG(address) (*(volatile uint8_t *)(address))
#define poke(address,value) (REG(address) = (value))
#define peek(address) REG(address)

enum {
    IO_PAGE = 1,
    MATRIX = 0xc000,
    VICKY = 0xd000,
    BORDER = 0xd004,
    CURSOR = 0xd010,
    INK = 0xd804,
    PAPER = 0xd840,
    TITLE = MATRIX + 13 * 40 + 14,
    FAR_CELL = MATRIX + 14 * 40 + 18,
    PULSE = MATRIX + 16 * 40 + 19
};

#ifdef __CC8B_65816__
/* On text page 2, $00:C242 is a blank screen cell. The same offset
 * in banks $20, $40 and $60 maps to three independent SRAM windows.
 * Derive one address from the live page register to exercise a dynamic
 * store against a constant load, then reverse those roles for '+'. */
static void show_banks(void)
{
    uint8_t page = peek(IO_PAGE);
    uint8_t bank = (uint8_t)(page << 5);
    uint16_t offset = MATRIX + ((uint16_t)page << 8) + 0x42u;
    eb_poke_far(0x20u, FAR_CELL, 'K');
    eb_poke_far(bank, offset, '2');
    eb_poke_far(0x60u, FAR_CELL, '+');

    /* A store that lost its bank byte would have changed the screen. */
    if (peek(FAR_CELL) != ' ') return;
    poke(FAR_CELL, eb_peek_far(0x20u, FAR_CELL));
    poke(FAR_CELL + 1u, eb_peek_far(0x40u, FAR_CELL));
    poke(FAR_CELL + 2u, eb_peek_far((uint8_t)(bank + 0x20u), offset));
}
#endif

void k2_probe(void)
{
    /* Fill the needed font cells ourselves, including on a cold loader. */
    static const uint8_t letters[12] = {
        ' ', 'C', '8', 'B', 'F', '2', '5', '6', 'K', '/', '*', '+'
    };
    static const uint8_t rows[96] = {
         0,  0,  0,  0,  0,  0,  0, 0,
        60, 98, 96, 96, 96, 98, 60, 0,
        60,102,102, 60,102,102, 60, 0,
       124,102,102,124,102,102,124, 0,
       126, 96, 96,124, 96, 96, 96, 0,
        60,102,  6, 12, 24, 48,126, 0,
       126, 96,124,  6,  6,102, 60, 0,
        60, 96, 96,124,102,102, 60, 0,
       102,108,120,112,120,108,102, 0,
         2,  6, 12, 24, 48, 96, 64, 0,
         0, 36, 24,126, 24, 36,  0, 0,
         0, 24, 24,126, 24, 24,  0, 0
    };
    static const uint8_t title[13] = {'C','C','8','B',' ','/',' ','F','2','5','6','K','2'};
    uint8_t i, j, pulse = 0u;
    uint16_t wait;
    poke(IO_PAGE, 0u);
    poke(VICKY, 1u);
    poke(VICKY + 1u, 6u);  /* Text only, doubled X and Y for 40 by 30. */
    poke(CURSOR, 0u);
    poke(BORDER, 0u);
    poke(INK, 216u);
    poke(INK + 1u, 247u);
    poke(INK + 2u, 100u);
    poke(PAPER, 42u);
    poke(PAPER + 1u, 22u);
    poke(PAPER + 2u, 12u);
    poke(IO_PAGE, 1u);
    for (i = 0u; i < 12u; ++i) {
        uint16_t glyph = MATRIX + ((uint16_t)letters[i] << 3);
        for (j = 0u; j < 8u; ++j) poke(glyph + j, rows[i * 8u + j]);
    }
    poke(IO_PAGE, 3u);
    for (wait = 0u; wait < 1200u; ++wait) poke(MATRIX + wait, 0x10u);
    poke(IO_PAGE, 2u);
    for (wait = 0u; wait < 1200u; ++wait) poke(MATRIX + wait, ' ');
    for (i = 0u; i < 13u; ++i) poke(TITLE + i, title[i]);
#ifdef __CC8B_65816__
    show_banks();
#endif

    for (;;) {
        poke(PULSE, pulse ? '+' : '*');
        pulse ^= 1u;
        /* Intentionally CPU paced. One MMU page read per iteration. */
        wait = 0u;
        do {
            peek(IO_PAGE);
            --wait;
        } while (wait);
    }
}

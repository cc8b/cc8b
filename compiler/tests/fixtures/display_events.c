/* A simulated adapter owns the schedule. The core receives ordinary
 * calls at each source timing point, with no interrupt ABI or pointers. */
#include <stdint.h>

static uint8_t frame_enabled, line_enabled;
static uint16_t selected_line;

static void select_line(uint16_t line)
{
    selected_line = line;
    line_enabled = 1u;
}

#define EB_HW_DISPLAY_VBLANK(enabled) (frame_enabled = (enabled))
#define EB_HW_DISPLAY_LINE select_line
#define EB_HW_DISPLAY_LINE_CANCEL() (line_enabled = 0u)
#include <cc8b_hw.h>
#include <cc8b_hw_display.h>

uint8_t display_events[24];
uint8_t display_count;

static void on_vblank(void)
{
    display_events[display_count++] = 1u;
}

static void on_line(uint16_t line)
{
    display_events[display_count++] = 2u;
    display_events[display_count++] = (uint8_t)line;
    display_events[display_count++] = (uint8_t)(line >> 8);
}

static void scan(uint16_t line)
{
    if (line_enabled && selected_line == line) on_line(line);
}

static void next_frame(void)
{
    if (frame_enabled) on_vblank();
    scan(0u);
    scan(44u);  /* Low byte of 300. This must never match line 300. */
    scan(300u);
}

void display_tick(void)
{
    display_count = 0u;
    EB_HW_DISPLAY_VBLANK(1u);
    EB_HW_DISPLAY_LINE(0u);
    next_frame();
    next_frame();
    EB_HW_DISPLAY_LINE(300u);
    next_frame();
    EB_HW_DISPLAY_VBLANK(0u);
    next_frame();
    EB_HW_DISPLAY_VBLANK(1u);
    EB_HW_DISPLAY_LINE_CANCEL();
    next_frame();
    EB_HW_DISPLAY_VBLANK(0u);
    next_frame();
}

#ifndef __EIGHTBIT__
#include <stdio.h>
int main(void)
{
    display_tick();
    return fwrite(display_events, 1, display_count, stdout) != display_count;
}
#endif

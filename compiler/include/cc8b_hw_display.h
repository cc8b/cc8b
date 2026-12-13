#ifndef CC8B_HW_DISPLAY_H
#define CC8B_HW_DISPLAY_H
#include <stdint.h>

/* Bind before including this header or <cc8b_hw.h>. Requests change the
 * adapter's schedule. They never invoke a handler synchronously.
 *
 * VBLANK(1) enables one event per source frame until VBLANK(0).
 * LINE(line) replaces the recurring source scanline (uint16_t, zero valid).
 * LINE_CANCEL() disables that event. The two schedules are independent.
 *
 * The adapter maps source timing, owns interrupts and calls the core's
 * named entry points in order when it is safe to do so. Never reenter
 * a suspended cc8b call. An unbound operation omits its arguments too.
 * Keep required state changes outside the requests. */
#ifndef EB_HW_DISPLAY_VBLANK
#define EB_HW_DISPLAY_VBLANK(enabled) ((void)0)
#endif

#if defined(EB_HW_DISPLAY_LINE) != defined(EB_HW_DISPLAY_LINE_CANCEL)
#error Bind EB_HW_DISPLAY_LINE and EB_HW_DISPLAY_LINE_CANCEL together
#endif
#ifndef EB_HW_DISPLAY_LINE
#define EB_HW_DISPLAY_LINE(line) ((void)0)
#define EB_HW_DISPLAY_LINE_CANCEL() ((void)0)
#endif

#endif

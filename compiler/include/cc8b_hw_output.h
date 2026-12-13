#ifndef CC8B_HW_OUTPUT_H
#define CC8B_HW_OUTPUT_H
#include <cc8b_hw_audio.h>

/* Include once AFTER binding the target outputs. Use this only for
 * presentation updates that the program can safely omit. An unconnected
 * output discards the entire expression, including argument evaluation.
 * Update gameplay state and sample volatile inputs before publishing.
 *
 * Inputs, collisions and tile/color storage need real implementations.
 * They never default to returning zero or dropping a write here. */
#ifndef EB_HW_SPRITE_WRITE
#define EB_HW_SPRITE_WRITE(slot, x, y, image, palette) ((void)0)
#endif
#ifndef EB_HW_SPRITE_FLAGS
#define EB_HW_SPRITE_FLAGS(slot, flags) ((void)0)
#endif
#ifndef EB_HW_SPRITES_CLEAR
#define EB_HW_SPRITES_CLEAR() ((void)0)
#endif
#ifndef EB_HW_SCROLL
#define EB_HW_SCROLL(region, x, y) ((void)0)
#endif
#ifndef EB_HW_VOICE_WRITE
#define EB_HW_VOICE_WRITE(channel, wave, step, volume) ((void)0)
#endif
#ifndef EB_HW_VOICE_PULSE
#define EB_HW_VOICE_PULSE(channel, width) ((void)0)
#endif
#ifndef EB_HW_VOICE_ENVELOPE
#define EB_HW_VOICE_ENVELOPE(channel, attack, decay, sustain, release) ((void)0)
#endif
#ifndef EB_HW_VOICE_GATE
#define EB_HW_VOICE_GATE(channel, on) ((void)0)
#endif
#endif

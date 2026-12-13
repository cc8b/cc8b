#ifndef CC8B_HW_AUDIO_H
#define CC8B_HW_AUDIO_H
#include <cc8b_hw.h>

/* Include after binding audio operations. These are ordered outputs. They
 * allocate no mixer, event queue or voice state. An absent output discards
 * its arguments, so keep timing and gameplay changes outside these calls.
 *
 * PLAY starts a named effect, sample, phrase or tune on a logical lane.
 * Another PLAY replaces it and restarts even the same cue. STOP affects
 * just that lane. The adapter supplies instruments, sample data and clock.
 * COMMAND carries a source sequencer's byte command and argument verbatim.
 * Repeated commands and zero values are observable events.
 * VOLUME sets master gain in the source's units, zero means silent.
 * COMMIT publishes the completed update to a buffered adapter. Preserve
 * every event and gate edge in order, including events in the same tick.
 * Committing alone never restarts an oscillator or advances game time.
 *
 * VOICE_PATCH selects a logical instrument for EB_WAVE_PATCH and sets
 * its initial modulation depths. VOICE_MODULATION changes the depth of
 * one input on that channel until another change or patch selection.
 * IDs and depths are bytes. Zero depth disables that input. Neither
 * operation triggers a note. An FM adapter maps inputs to operators.
 *
 * Voice bindings stay optional here. A core may retain a readable voice
 * bank when EB_HW_VOICE_WRITE is absent. For fully optional voice and
 * graphics outputs include <cc8b_hw_output.h> instead. */
#ifndef EB_HW_AUDIO_PLAY
#define EB_HW_AUDIO_PLAY(lane, cue, flags) ((void)0)
#endif
#ifndef EB_HW_AUDIO_STOP
#define EB_HW_AUDIO_STOP(lane) ((void)0)
#endif
#ifndef EB_HW_AUDIO_COMMAND
#define EB_HW_AUDIO_COMMAND(command, value) ((void)0)
#endif
#ifndef EB_HW_AUDIO_VOLUME
#define EB_HW_AUDIO_VOLUME(level) ((void)0)
#endif
#ifndef EB_HW_AUDIO_COMMIT
#define EB_HW_AUDIO_COMMIT() ((void)0)
#endif
#ifndef EB_HW_VOICE_PATCH
#define EB_HW_VOICE_PATCH(channel, patch) ((void)0)
#endif
#ifndef EB_HW_VOICE_MODULATION
#define EB_HW_VOICE_MODULATION(channel, modulator, depth) ((void)0)
#endif
#endif

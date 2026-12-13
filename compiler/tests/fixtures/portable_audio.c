/* A byte recorder stands in for a device. The format belongs to this
 * adapter. A target can write a synthesizer or start a sample directly. */
#include <stdint.h>
#include <cc8b_hw.h>

volatile uint8_t sound_events[48];
uint8_t sound_count;

static void send(uint8_t byte)
{
    sound_events[sound_count++] = byte;
}

static void play(uint8_t lane, uint8_t cue, uint8_t flags)
{
    send(0x10u | lane);
    send(cue);
    send(flags);
}

static void command(uint8_t id, uint8_t value)
{
    send(0x20u | id);
    send(value);
}

static void voice(uint8_t channel, uint8_t wave, uint16_t step, uint8_t level)
{
    send(0x30u | channel);
    send(wave);
    send((uint8_t)step);
    send((uint8_t)(step >> 8));
    send(level);
}

static void gate(uint8_t channel, uint8_t on)
{
    send(0x40u | channel);
    send(on);
}

static void patch(uint8_t channel, uint8_t instrument)
{
    send(0x80u | channel);
    send(instrument);
}

static void modulation(uint8_t channel, uint8_t modulator, uint8_t depth)
{
    send(0x90u | channel);
    send(modulator);
    send(depth);
}

#define EB_HW_AUDIO_PLAY play
#define EB_HW_AUDIO_STOP(lane) send(0x50u | (lane))
#define EB_HW_AUDIO_COMMAND command
#define EB_HW_AUDIO_VOLUME(level) send(0x60u | (level))
#define EB_HW_AUDIO_COMMIT() send(0x70u)
#define EB_HW_VOICE_WRITE voice
#define EB_HW_VOICE_GATE gate
#define EB_HW_VOICE_PATCH patch
#define EB_HW_VOICE_MODULATION modulation
#include <cc8b_hw_audio.h>

/* Test a looping tune, repeated effects, a sequencer pulse, and a
 * same-tick note retrigger. Only the first lane stops at the end. */
void audio_tick(void)
{
    sound_count = 0u;
    EB_HW_AUDIO_VOLUME(15u);
    EB_HW_AUDIO_PLAY(0u, 7u, EB_AUDIO_LOOP);
    EB_HW_AUDIO_PLAY(1u, 2u, EB_AUDIO_ONCE);
    EB_HW_AUDIO_PLAY(1u, 2u, EB_AUDIO_ONCE);
    EB_HW_AUDIO_COMMAND(3u, 1u);
    EB_HW_AUDIO_COMMAND(3u, 1u);
    EB_HW_AUDIO_COMMAND(3u, 0u);
    EB_HW_VOICE_GATE(2u, 0u);
    EB_HW_VOICE_WRITE(2u, EB_WAVE_PULSE, 0xabcdu, 11u);
    EB_HW_VOICE_GATE(2u, 1u);
    EB_HW_AUDIO_COMMIT();
    /* Change the timbre of a held FM note without a second key-on. */
    EB_HW_VOICE_PATCH(1u, 23u);
    EB_HW_VOICE_MODULATION(1u, 0u, 255u);
    EB_HW_VOICE_WRITE(1u, EB_WAVE_PATCH, 0x1234u, 13u);
    EB_HW_VOICE_GATE(1u, 1u);
    EB_HW_AUDIO_COMMIT();
    EB_HW_VOICE_MODULATION(1u, 0u, 0u);
    EB_HW_AUDIO_STOP(0u);
    EB_HW_AUDIO_VOLUME(0u);
    EB_HW_AUDIO_COMMIT();
}

#ifndef __EIGHTBIT__
#include <stdio.h>
int main(void)
{
    audio_tick();
    return fwrite((const void *)sound_events, 1, sound_count, stdout) != sound_count;
}
#endif

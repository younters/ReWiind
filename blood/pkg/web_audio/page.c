// The exports under the names that web gives them, and what lives between them.

#include <stddef.h>
#include <stdint.h>

#ifndef __wasm__
#error "the web_audio package is for WebAssembly"
#endif

#define EXPORT(name) __attribute__((export_name(#name))) name
#define MOST_FRAMES 4096

uint64_t alchemii_web_audio_start(uint32_t host_rate, uint32_t latency_ms);
void alchemii_web_audio_push(uint64_t stream, uint32_t rate, const int16_t *samples, size_t count);
void alchemii_web_audio_fill(uint64_t stream, float *output, size_t count);
void alchemii_web_audio_volume(uint64_t stream, float volume, uint32_t mute);
double alchemii_web_audio_buffered(uint64_t stream);

static uint64_t stream;
// Eight pairs, right before left as the console has them.
static int16_t samples[16];
static float output[2 * MOST_FRAMES];

void EXPORT(audio_init)(uint32_t host_rate, uint32_t latency_ms) { stream = alchemii_web_audio_start(host_rate, latency_ms); }
int16_t *EXPORT(audio_samples)(void) { return samples; }
void EXPORT(audio_push)(uint32_t rate) { alchemii_web_audio_push(stream, rate, samples, 16); }
const float *EXPORT(audio_fill)(uint32_t frames) {
    if (frames > MOST_FRAMES) __builtin_trap();
    alchemii_web_audio_fill(stream, output, 2 * (size_t)frames);
    return output;
}
void EXPORT(audio_volume)(float volume, uint32_t mute) { alchemii_web_audio_volume(stream, volume, mute); }
double EXPORT(audio_buffered)(void) { return alchemii_web_audio_buffered(stream); }

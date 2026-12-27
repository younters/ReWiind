// The functions of app.js and the exports it calls, by name. The page around the screens is asked in JSON; an answer
// stays in JavaScript until its length is known here and there is room for it.
#ifdef __wasm__
#include <stddef.h>
#include <stdint.h>

#include "half.h"

#define IMPORT(module, name) __attribute__((import_module(module), import_name(name)))
#define EXPORT(name) __attribute__((export_name(name), used))

IMPORT("shell", "ask") uint32_t shell_ask(const uint8_t *name, uint32_t name_length, const uint8_t *arg, uint32_t arg_length);
IMPORT("shell", "kept") int32_t shell_kept(const uint8_t *key, uint32_t length);
IMPORT("shell", "answer") void shell_answer(uint8_t *text);
IMPORT("shell", "keep") int32_t shell_keep(const uint8_t *key, uint32_t key_length, const uint8_t *value, uint32_t value_length);
IMPORT("shell", "wall") double shell_wall(void);
IMPORT("shell", "east") double shell_east(double ms);
IMPORT("shell", "turned") void shell_turned(double next, uint32_t flags, float x, float y, float w, float h);

IMPORT("sound", "ahead") double sound_ahead(void);
IMPORT("sound", "load") int32_t sound_load(uint32_t id, const float *frames, uint32_t samples);
IMPORT("sound", "play") void sound_play(uint32_t id, double wait, float gain, uint32_t ducks);
IMPORT("sound", "hush") void sound_hush(void);
IMPORT("sound", "music") void sound_music(const float *frames, uint32_t samples);

uint32_t alchemii_shell_ask(const uint8_t *name, size_t name_length, const uint8_t *arg, size_t arg_length) { return shell_ask(name, name_length, arg, arg_length); }
int32_t alchemii_shell_kept(const uint8_t *key, size_t length) { return shell_kept(key, length); }
void alchemii_shell_answer(uint8_t *text, size_t room) {
    if (room) shell_answer(text);
}
uint32_t alchemii_shell_keep(const uint8_t *key, size_t key_length, const uint8_t *value, size_t value_length) { return shell_keep(key, key_length, value, value_length); }
double alchemii_shell_wall(void) { return shell_wall(); }
double alchemii_shell_east(double ms) { return shell_east(ms); }
void alchemii_shell_turned(double next, uint32_t flags, float x, float y, float w, float h) { shell_turned(next, flags, x, y, w, h); }

double alchemii_sound_ahead(void) { return sound_ahead(); }
uint32_t alchemii_sound_load(uint32_t id, const float *frames, size_t samples) { return sound_load(id, frames, samples); }
void alchemii_sound_play(uint32_t id, double wait, float gain, uint32_t ducks) { sound_play(id, wait, gain, ducks); }
void alchemii_sound_hush(void) { sound_hush(); }
void alchemii_sound_music(const float *frames, size_t samples) { sound_music(frames, samples); }

double alchemii_screens_call(uint32_t kind, double a, double b, double c, double d);

// webgpu-imports.mjs settles what the GPU answers under this name.
EXPORT("alchemii_webgpu_settled") void settled(uint32_t token, int32_t status, uint32_t value) { alchemii_screens_call(0, token, status, value, 0); }
EXPORT("screens_call") double call(uint32_t kind, double a, double b, double c, double d) { return alchemii_screens_call(kind, a, b, c, d); }
#endif

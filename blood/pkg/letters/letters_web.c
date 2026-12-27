// Letters in the browser: the page around the module (web_screens/app.js) has its canvas measure and draw them.
#ifdef __wasm__
#include <stdint.h>
#define IMPORT(name) __attribute__((import_module("letters"), import_name(name)))
IMPORT("shape") uint32_t web_shape(float px, const uint8_t *text, uint32_t len, uint32_t *ids, float *places, uint32_t room, float *line);
IMPORT("draw") uint32_t web_draw(uint32_t font, uint32_t glyph, float phase, uint8_t *cover, uint32_t room, int32_t *box);
uint64_t alchemii_letters_open(void) { return 1; }
void alchemii_letters_close(uint64_t letters) { (void)letters; }
uint64_t alchemii_letters_shape(uint64_t letters, float px, const uint8_t *text, uint64_t len, uint32_t *ids, float *places, uint64_t room, float *line) {
    (void)letters;
    return web_shape(px, text, (uint32_t)len, ids, places, (uint32_t)room, line);
}
uint64_t alchemii_letters_draw(uint64_t letters, uint32_t font, uint32_t glyph, float phase, float shade, uint8_t *cover, uint64_t room, int32_t *box) {
    (void)letters; (void)shade;
    return web_draw(font, glyph, phase, cover, (uint32_t)room, box);
}
#endif

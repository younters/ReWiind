// The letters of the screens: what each platform's own text library does for `letters.blood`.
#include <stdint.h>

// Inter Medium, in the program itself: Blood has no way to embed a file yet.
static const uint8_t inter_medium[] = {
#embed "font/Inter-Medium.ttf"
};

// The fonts in use, or null. One thread at a time may use it.
void *alchemii_letters_open(void);
void alchemii_letters_close(void *letters);

// Puts one line of UTF-8 at `px` pixels an em into glyphs: a number for the font and one for the glyph in `ids`, the
// pen's way to the right and the distance below the baseline in `places`. At most `room` glyphs. `line` receives the
// width, and how far the font reaches above and below the baseline and its capitals above it. Returns how many.
uint64_t alchemii_letters_shape(void *letters, float px, const uint8_t *text, uint64_t len, uint32_t *ids, float *places, uint64_t room, float *line);

// Draws a glyph whose pen stands `phase` of a pixel right of a pixel's edge: the cover of each pixel, row by row from
// the top. `shade`, 0 to 1, is how much light the ink gives. `box` receives its left edge from the pen's pixel, its top below
// the baseline (negative above it), its width and its height. Returns the bytes, 0 if there is nothing to draw, or
// what it would take if `room` is too small.
uint64_t alchemii_letters_draw(void *letters, uint32_t font, uint32_t glyph, float phase, float shade, uint8_t *cover, uint64_t room, int32_t *box);

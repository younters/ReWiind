// Letters by CoreText, thickened by the lightness of the ink like all text on the Mac.
#include "letters.h"
#include <CoreGraphics/CoreGraphics.h>
#include <CoreText/CoreText.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    CGFontRef face;
    CTFontRef *fonts;
    uint32_t count, room;
} Letters;

void *alchemii_letters_open(void) {
    CFDataRef data = CFDataCreateWithBytesNoCopy(NULL, inter_medium, sizeof inter_medium, kCFAllocatorNull);
    CGDataProviderRef provider = data ? CGDataProviderCreateWithCFData(data) : NULL;
    CGFontRef face = provider ? CGFontCreateWithDataProvider(provider) : NULL;
    if (provider) CGDataProviderRelease(provider);
    if (data) CFRelease(data);
    Letters *l = face ? calloc(1, sizeof *l) : NULL;
    if (l) l->face = face;
    else if (face) CGFontRelease(face);
    return l;
}

void alchemii_letters_close(void *letters) {
    Letters *l = letters;
    if (!l) return;
    for (uint32_t i = 0; i < l->count; i++) CFRelease(l->fonts[i]);
    free(l->fonts);
    CGFontRelease(l->face);
    free(l);
}

// The number of a font, which has its size. UINT32_MAX without memory.
static uint32_t number(Letters *l, CTFontRef font) {
    for (uint32_t i = 0; i < l->count; i++) if (CFEqual(l->fonts[i], font)) return i;
    if (l->count == l->room) {
        uint32_t room = l->room ? l->room * 2 : 16;
        CTFontRef *more = realloc(l->fonts, room * sizeof *more);
        if (!more) return UINT32_MAX;
        l->fonts = more;
        l->room = room;
    }
    l->fonts[l->count] = CFRetain(font);
    return l->count++;
}

// Inter at a size, made once.
static CTFontRef sized(Letters *l, float px) {
    for (uint32_t i = 0; i < l->count; i++) {
        if (CTFontGetSize(l->fonts[i]) != px) continue;
        CGFontRef own = CTFontCopyGraphicsFont(l->fonts[i], NULL);
        bool same = own == l->face;
        if (own) CGFontRelease(own);
        if (same) return CFRetain(l->fonts[i]);
    }
    CTFontRef font = CTFontCreateWithGraphicsFont(l->face, px, NULL, NULL);
    if (font) number(l, font);
    return font;
}

uint64_t alchemii_letters_shape(void *letters, float px, const uint8_t *text, uint64_t len, uint32_t *ids, float *places, uint64_t room, float *line) {
    Letters *l = letters;
    CTFontRef font = sized(l, px);
    if (!font) return 0;
    line[0] = 0;
    line[1] = CTFontGetAscent(font);
    line[2] = CTFontGetDescent(font);
    line[3] = CTFontGetCapHeight(font);
    CFStringRef string = CFStringCreateWithBytes(NULL, text, len, kCFStringEncodingUTF8, false);
    CFDictionaryRef looks = CFDictionaryCreate(NULL, (const void *[]){kCTFontAttributeName}, (const void *[]){font}, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFAttributedStringRef styled = string && looks ? CFAttributedStringCreate(NULL, string, looks) : NULL;
    CTLineRef row = styled ? CTLineCreateWithAttributedString(styled) : NULL;
    uint64_t count = 0;
    if (row) {
        line[0] = CTLineGetTypographicBounds(row, NULL, NULL, NULL);
        CFArrayRef runs = CTLineGetGlyphRuns(row);
        for (CFIndex r = 0; r < CFArrayGetCount(runs); r++) {
            CTRunRef run = CFArrayGetValueAtIndex(runs, r);
            CTFontRef used = CFDictionaryGetValue(CTRunGetAttributes(run), kCTFontAttributeName);
            uint32_t which = used ? number(l, used) : UINT32_MAX;
            if (which == UINT32_MAX) continue;
            for (CFIndex i = 0; i < CTRunGetGlyphCount(run) && count < room; i++) {
                CGGlyph glyph;
                CGPoint at;
                CTRunGetGlyphs(run, CFRangeMake(i, 1), &glyph);
                CTRunGetPositions(run, CFRangeMake(i, 1), &at);
                ids[count * 2] = which;
                ids[count * 2 + 1] = glyph;
                places[count * 2] = at.x;
                places[count * 2 + 1] = -at.y;
                count++;
            }
        }
        CFRelease(row);
    }
    if (styled) CFRelease(styled);
    if (looks) CFRelease(looks);
    if (string) CFRelease(string);
    CFRelease(font);
    return count;
}

uint64_t alchemii_letters_draw(void *letters, uint32_t font, uint32_t glyph, float phase, float shade, uint8_t *cover, uint64_t room, int32_t *box) {
    Letters *l = letters;
    if (font >= l->count) return 0;
    CTFontRef f = l->fonts[font];
    CGGlyph g = glyph;
    CGRect body = CTFontGetBoundingRectsForGlyphs(f, kCTFontOrientationHorizontal, &g, NULL, 1);
    if (CGRectIsEmpty(body) || CGRectIsNull(body)) return 0;
    // Room for what the thickening adds.
    const int more = 2 + (int)(CTFontGetSize(f) / 24);
    int left = (int)floor(body.origin.x + phase) - more, right = (int)ceil(CGRectGetMaxX(body) + phase) + more;
    int bottom = (int)floor(body.origin.y) - more, top = (int)ceil(CGRectGetMaxY(body)) + more;
    uint64_t w = right - left, h = top - bottom;
    box[0] = left;
    box[1] = -top;
    box[2] = (int32_t)w;
    box[3] = (int32_t)h;
    if (w * h > room) return w * h;
    memset(cover, 0, w * h);
    // How much it thickens goes by the light in the colour, not by its number.
    const CGFloat ink = shade <= 0.0031308 ? shade * 12.92 : 1.055 * pow(shade, 1 / 2.4) - 0.055;
    CGContextRef c = CGBitmapContextCreate(cover, w, h, 8, w, NULL, kCGImageAlphaOnly);
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGColorRef color = space ? CGColorCreate(space, (CGFloat[]){ink, ink, ink, 1}) : NULL;
    if (c && color) {
        CGContextSetAllowsFontSmoothing(c, true);
        CGContextSetShouldSmoothFonts(c, true);
        CGContextSetAllowsFontSubpixelPositioning(c, true);
        CGContextSetShouldSubpixelPositionFonts(c, true);
        CGContextSetAllowsFontSubpixelQuantization(c, false);
        CGContextSetShouldSubpixelQuantizeFonts(c, false);
        CGContextSetFillColorWithColor(c, color);
        CGPoint pen = {phase - left, -bottom};
        CTFontDrawGlyphs(f, &g, &pen, 1, c);
    }
    if (color) CGColorRelease(color);
    if (space) CGColorSpaceRelease(space);
    if (c) CGContextRelease(c);
    return w * h;
}

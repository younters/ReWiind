// Letters by HarfBuzz and FreeType, without hinting. What Inter lacks comes from the fonts that Fontconfig names.
#include "letters.h"
#include <fontconfig/fontconfig.h>
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_OUTLINE_H
#include <harfbuzz/hb-ft.h>
#include <harfbuzz/hb.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>

typedef struct { FT_Face face; hb_font_t *shaper; char *path; int index; } Face;
// A face at a size.
typedef struct { uint32_t face; float px; } Sized;

typedef struct {
    FT_Library library;
    Face *faces;
    uint32_t face_count;
    Sized *fonts;
    uint32_t font_count;
    FcConfig *config;
    bool looked;
} Letters;

static const uint32_t NONE = UINT32_MAX;

static uint32_t add_face(Letters *l, FT_Face face, const char *path, int index) {
    Face *more = realloc(l->faces, (l->face_count + 1) * sizeof *more);
    if (!more) return NONE;
    l->faces = more;
    // Unhinted, and shaped in units of the font, so that one shaper serves all sizes.
    FT_Set_Char_Size(face, 0, face->units_per_EM ? face->units_per_EM * 64 : 1000 * 64, 72, 72);
    hb_face_t *own = hb_ft_face_create_referenced(face);
    hb_font_t *shaper = hb_font_create(own);
    hb_face_destroy(own);
    more[l->face_count] = (Face){face, shaper, path ? strdup(path) : NULL, index};
    return l->face_count++;
}

void *alchemii_letters_open(void) {
    Letters *l = calloc(1, sizeof *l);
    FT_Face face;
    if (!l) return NULL;
    if (FT_Init_FreeType(&l->library)) { free(l); return NULL; }
    if (FT_New_Memory_Face(l->library, inter_medium, sizeof inter_medium, 0, &face) || add_face(l, face, NULL, 0) == NONE) {
        FT_Done_FreeType(l->library);
        free(l);
        return NULL;
    }
    return l;
}

void alchemii_letters_close(void *letters) {
    Letters *l = letters;
    if (!l) return;
    for (uint32_t i = 0; i < l->face_count; i++) {
        hb_font_destroy(l->faces[i].shaper);
        FT_Done_Face(l->faces[i].face);
        free(l->faces[i].path);
    }
    if (l->config) FcConfigDestroy(l->config);
    FT_Done_FreeType(l->library);
    free(l->faces);
    free(l->fonts);
    free(l);
}

static uint32_t number(Letters *l, uint32_t face, float px) {
    for (uint32_t i = 0; i < l->font_count; i++) if (l->fonts[i].face == face && l->fonts[i].px == px) return i;
    Sized *more = realloc(l->fonts, (l->font_count + 1) * sizeof *more);
    if (!more) return NONE;
    l->fonts = more;
    more[l->font_count] = (Sized){face, px};
    return l->font_count++;
}

static uint32_t next_scalar(const uint8_t *text, uint64_t len, uint64_t *at) {
    uint32_t c = text[(*at)++];
    int more = c >= 0xf0 ? 3 : c >= 0xe0 ? 2 : c >= 0xc0 ? 1 : 0;
    if (more) c &= 0x3f >> more;
    while (more-- && *at < len && (text[*at] & 0xc0) == 0x80) c = c << 6 | (text[(*at)++] & 0x3f);
    return c;
}

// The face for a character: the first that has it, else the one Fontconfig finds nearest to Inter, else Inter.
static uint32_t face_for(Letters *l, uint32_t c) {
    for (uint32_t i = 0; i < l->face_count; i++) if (FT_Get_Char_Index(l->faces[i].face, c)) return i;
    if (!l->looked) {
        l->looked = true;
        l->config = FcInitLoadConfigAndFonts();
    }
    if (!l->config) return 0;
    uint32_t found = 0;
    FcPattern *wish = FcPatternCreate();
    FcCharSet *set = FcCharSetCreate();
    FcCharSetAddChar(set, c);
    FcPatternAddCharSet(wish, FC_CHARSET, set);
    FcPatternAddString(wish, FC_FAMILY, (const FcChar8 *)"sans-serif");
    FcPatternAddInteger(wish, FC_WEIGHT, FC_WEIGHT_MEDIUM);
    FcPatternAddBool(wish, FC_SCALABLE, FcTrue);
    FcConfigSubstitute(l->config, wish, FcMatchPattern);
    FcDefaultSubstitute(wish);
    FcResult result;
    FcPattern *match = FcFontMatch(l->config, wish, &result);
    FcChar8 *path;
    int index = 0;
    if (match && FcPatternGetString(match, FC_FILE, 0, &path) == FcResultMatch) {
        FcPatternGetInteger(match, FC_INDEX, 0, &index);
        FT_Face face;
        if (!FT_New_Face(l->library, (const char *)path, index, &face)) {
            uint32_t added = FT_Get_Char_Index(face, c) && FT_IS_SCALABLE(face) ? add_face(l, face, (const char *)path, index) : NONE;
            if (added == NONE) FT_Done_Face(face); else found = added;
        }
    }
    if (match) FcPatternDestroy(match);
    FcCharSetDestroy(set);
    FcPatternDestroy(wish);
    return found;
}

uint64_t alchemii_letters_shape(void *letters, float px, const uint8_t *text, uint64_t len, uint32_t *ids, float *places, uint64_t room, float *line) {
    Letters *l = letters;
    FT_Face inter = l->faces[0].face;
    const float em = px / inter->units_per_EM;
    line[0] = 0;
    line[1] = inter->ascender * em;
    line[2] = -inter->descender * em;
    FT_Load_Char(inter, 'H', FT_LOAD_NO_HINTING | FT_LOAD_NO_BITMAP | FT_LOAD_NO_SCALE);
    line[3] = inter->glyph->metrics.horiBearingY * em;
    uint64_t count = 0, start = 0;
    float pen = 0;
    hb_buffer_t *buffer = hb_buffer_create();
    while (start < len) {
        // The next stretch of one face. A joiner or a mark over a letter stays with what is before it.
        uint64_t end = start;
        uint32_t face = NONE;
        while (end < len) {
            uint64_t next = end;
            uint32_t c = next_scalar(text, len, &next);
            hb_unicode_general_category_t kind = hb_unicode_general_category(hb_unicode_funcs_get_default(), c);
            bool follows = kind == HB_UNICODE_GENERAL_CATEGORY_NON_SPACING_MARK || kind == HB_UNICODE_GENERAL_CATEGORY_FORMAT || kind == HB_UNICODE_GENERAL_CATEGORY_ENCLOSING_MARK;
            if (face == NONE) face = face_for(l, c);
            else if (!follows && face_for(l, c) != face) break;
            end = next;
        }
        hb_buffer_reset(buffer);
        hb_buffer_add_utf8(buffer, (const char *)text, (int)len, (unsigned)start, (int)(end - start));
        hb_buffer_guess_segment_properties(buffer);
        hb_shape(l->faces[face].shaper, buffer, NULL, 0);
        unsigned n;
        const hb_glyph_info_t *infos = hb_buffer_get_glyph_infos(buffer, &n);
        const hb_glyph_position_t *steps = hb_buffer_get_glyph_positions(buffer, &n);
        const float unit = px / hb_face_get_upem(hb_font_get_face(l->faces[face].shaper));
        const uint32_t which = number(l, face, px);
        for (unsigned i = 0; i < n && count < room && which != NONE; i++) {
            ids[count * 2] = which;
            ids[count * 2 + 1] = infos[i].codepoint;
            places[count * 2] = pen + steps[i].x_offset * unit;
            places[count * 2 + 1] = -steps[i].y_offset * unit;
            pen += steps[i].x_advance * unit;
            count++;
        }
        start = end;
    }
    hb_buffer_destroy(buffer);
    line[0] = pen;
    return count;
}

uint64_t alchemii_letters_draw(void *letters, uint32_t font, uint32_t glyph, float phase, float shade, uint8_t *cover, uint64_t room, int32_t *box) {
    (void)shade;
    Letters *l = letters;
    if (font >= l->font_count) return 0;
    FT_Face face = l->faces[l->fonts[font].face].face;
    FT_Set_Char_Size(face, 0, (FT_F26Dot6)lroundf(l->fonts[font].px * 64), 72, 72);
    if (FT_Load_Glyph(face, glyph, FT_LOAD_NO_HINTING | FT_LOAD_NO_BITMAP) || face->glyph->format != FT_GLYPH_FORMAT_OUTLINE) return 0;
    FT_Outline_Translate(&face->glyph->outline, lroundf(phase * 64), 0);
    if (FT_Render_Glyph(face->glyph, FT_RENDER_MODE_NORMAL)) return 0;
    const FT_Bitmap *b = &face->glyph->bitmap;
    const uint64_t size = (uint64_t)b->width * b->rows;
    box[0] = face->glyph->bitmap_left;
    box[1] = -face->glyph->bitmap_top;
    box[2] = (int32_t)b->width;
    box[3] = (int32_t)b->rows;
    if (size > room) return size;
    for (unsigned y = 0; y < b->rows; y++) memcpy(cover + (uint64_t)y * b->width, b->buffer + (ptrdiff_t)y * b->pitch, b->width);
    return size;
}

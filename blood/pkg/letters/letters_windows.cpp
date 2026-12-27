// DirectWrite shapes the bundled Inter face and chooses Windows fallback
// fonts for the characters Inter does not cover.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <dwrite_3.h>
#include <stdlib.h>
#include <limits.h>
extern "C" {
#include "letters.h"
}

struct SizedFace {
    IDWriteFontFace *face;
    float em;
};

struct Letters {
    IDWriteFactory5 *factory;
    IDWriteInMemoryFontFileLoader *loader;
    IDWriteFontCollection1 *collection;
    SizedFace *fonts;
    uint32_t count;
};

template<typename T> static void release(T *p) { if (p) p->Release(); }

void rewiind_letters_close(void *ptr) {
    auto *l = static_cast<Letters *>(ptr);
    if (!l) return;
    for (uint32_t i = 0; i < l->count; i++) release(l->fonts[i].face);
    free(l->fonts);
    release(l->collection);
    if (l->loader) l->factory->UnregisterFontFileLoader(l->loader);
    release(l->loader);
    release(l->factory);
    free(l);
}

void *rewiind_letters_open(void) {
    auto *l = static_cast<Letters *>(calloc(1, sizeof(Letters)));
    if (!l) return nullptr;
    IDWriteFontFile *file = nullptr;
    IDWriteFontSetBuilder1 *builder = nullptr;
    IDWriteFontSet *set = nullptr;
    bool ok = SUCCEEDED(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED, __uuidof(IDWriteFactory5),
                                            reinterpret_cast<IUnknown **>(&l->factory))) &&
              SUCCEEDED(l->factory->CreateInMemoryFontFileLoader(&l->loader)) &&
              SUCCEEDED(l->factory->RegisterFontFileLoader(l->loader)) &&
              SUCCEEDED(l->loader->CreateInMemoryFontFileReference(l->factory, inter_medium, sizeof inter_medium, nullptr, &file)) &&
              SUCCEEDED(l->factory->CreateFontSetBuilder(&builder)) &&
              SUCCEEDED(builder->AddFontFile(file)) && SUCCEEDED(builder->CreateFontSet(&set)) &&
              SUCCEEDED(l->factory->CreateFontCollectionFromFontSet(set, &l->collection));
    release(set);
    release(builder);
    release(file);
    if (!ok) { rewiind_letters_close(l); return nullptr; }
    return l;
}

// Draw() calls synchronously. Keep the native face and size until the last
// glyph from this sheet has been rasterized, including fallback runs.
struct Line final : IDWriteTextRenderer {
    Letters *letters;
    uint32_t *ids;
    float *positions, *line;
    uint64_t count, room;
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void **out) override {
        if (!out) return E_POINTER;
        *out = nullptr;
        if (iid != __uuidof(IUnknown) && iid != __uuidof(IDWriteTextRenderer) && iid != __uuidof(IDWritePixelSnapping))
            return E_NOINTERFACE;
        *out = static_cast<IDWriteTextRenderer *>(this);
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return 2; }
    ULONG STDMETHODCALLTYPE Release() override { return 1; }
    HRESULT STDMETHODCALLTYPE IsPixelSnappingDisabled(void *, BOOL *off) override { *off = TRUE; return S_OK; }
    HRESULT STDMETHODCALLTYPE GetCurrentTransform(void *, DWRITE_MATRIX *m) override { *m = {1,0,0,1,0,0}; return S_OK; }
    HRESULT STDMETHODCALLTYPE GetPixelsPerDip(void *, float *value) override { *value = 1; return S_OK; }
    HRESULT STDMETHODCALLTYPE DrawInlineObject(void *, float, float, IDWriteInlineObject *, BOOL, BOOL, IUnknown *) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE DrawUnderline(void *, float, float, const DWRITE_UNDERLINE *, IUnknown *) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE DrawStrikethrough(void *, float, float, const DWRITE_STRIKETHROUGH *, IUnknown *) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE DrawGlyphRun(void *, float pen, float, DWRITE_MEASURING_MODE,
            const DWRITE_GLYPH_RUN *run, const DWRITE_GLYPH_RUN_DESCRIPTION *, IUnknown *) override {
        uint32_t font = 0;
        while (font < letters->count && (letters->fonts[font].face != run->fontFace ||
               letters->fonts[font].em != run->fontEmSize)) ++font;
        if (font == letters->count) {
            auto *more = static_cast<SizedFace *>(realloc(letters->fonts, (font + 1) * sizeof(SizedFace)));
            if (!more) return E_OUTOFMEMORY;
            letters->fonts = more;
            run->fontFace->AddRef();
            letters->fonts[font] = {run->fontFace, run->fontEmSize};
            ++letters->count;
        }
        if (!count) {
            DWRITE_FONT_METRICS metrics{};
            run->fontFace->GetMetrics(&metrics);
            float scale = run->fontEmSize / metrics.designUnitsPerEm;
            line[1] = scale * metrics.ascent;
            line[2] = scale * metrics.descent;
            line[3] = scale * metrics.capHeight;
        }
        bool rtl = (run->bidiLevel & 1) != 0;
        for (uint32_t i = 0; i < run->glyphCount && count < room; ++i) {
            const auto delta = run->glyphOffsets ? run->glyphOffsets[i] : DWRITE_GLYPH_OFFSET{};
            if (rtl) pen -= run->glyphAdvances[i];
            ids[2 * count] = font;
            ids[2 * count + 1] = run->glyphIndices[i];
            positions[2 * count] = pen + (rtl ? -delta.advanceOffset : delta.advanceOffset);
            positions[2 * count + 1] = -delta.ascenderOffset;
            if (!rtl) pen += run->glyphAdvances[i];
            ++count;
        }
        return S_OK;
    }
};

uint64_t rewiind_letters_shape(void *ptr, float px, const uint8_t *text, uint64_t len, uint32_t *ids,
                               float *positions, uint64_t room, float *line) {
    auto *l = static_cast<Letters *>(ptr);
    line[0] = 0;
    line[1] = px;
    line[2] = px * 0.25f;
    line[3] = px * 0.73f;
    if (!len || len > INT_MAX || px <= 0) return 0;
    auto *wide = static_cast<wchar_t *>(malloc(len * sizeof(wchar_t)));
    if (!wide) return 0;
    int n = MultiByteToWideChar(CP_UTF8, 0, reinterpret_cast<const char *>(text), int(len), wide, int(len));
    IDWriteTextFormat *format = nullptr;
    IDWriteTextLayout *layout = nullptr;
    Line renderer{};
    renderer.letters = l;
    renderer.ids = ids;
    renderer.positions = positions;
    renderer.line = line;
    renderer.room = room;
    renderer.count = 0;
    if (n && SUCCEEDED(l->factory->CreateTextFormat(L"Inter", l->collection, DWRITE_FONT_WEIGHT_MEDIUM,
                 DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px, L"en-us", &format)) &&
        SUCCEEDED(l->factory->CreateTextLayout(wide, n, format, 1000000.0f, px * 4, &layout))) {
        layout->SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        DWRITE_TEXT_METRICS m{};
        if (SUCCEEDED(layout->GetMetrics(&m))) line[0] = m.widthIncludingTrailingWhitespace;
        if (FAILED(layout->Draw(nullptr, &renderer, 0, 0))) renderer.count = 0;
    }
    release(layout);
    release(format);
    free(wide);
    return renderer.count;
}

uint64_t rewiind_letters_draw(void *ptr, uint32_t font, uint32_t glyph, float phase, float shade,
                              uint8_t *cover, uint64_t room, int32_t *box) {
    (void)shade;
    auto *l = static_cast<Letters *>(ptr);
    if (font >= l->count) return 0;
    const auto &sized = l->fonts[font];
    UINT16 index = UINT16(glyph);
    float advance = 0;
    DWRITE_GLYPH_OFFSET offset{};
    DWRITE_GLYPH_RUN run{sized.face, sized.em, 1, &index, &advance, &offset, FALSE, 0};
    IDWriteGlyphRunAnalysis *analysis = nullptr;
    IDWriteFactory *factory = l->factory;
    if (FAILED(factory->CreateGlyphRunAnalysis(&run, 1.0f, nullptr, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
               DWRITE_MEASURING_MODE_NATURAL, phase, 0, &analysis))) return 0;
    RECT ink{};
    uint64_t size = 0;
    const auto texture = DWRITE_TEXTURE_CLEARTYPE_3x1;
    if (SUCCEEDED(analysis->GetAlphaTextureBounds(texture, &ink)) && ink.right > ink.left && ink.bottom > ink.top) {
        box[0] = ink.left;
        box[1] = ink.top;
        box[2] = ink.right - ink.left;
        box[3] = ink.bottom - ink.top;
        size = uint64_t(box[2]) * box[3];
        if (size > UINT_MAX / 3) size = 0;
        if (size && size <= room) {
            auto *pixels = static_cast<BYTE *>(malloc(size * 3));
            if (!pixels || FAILED(analysis->CreateAlphaTexture(texture, &ink, pixels, UINT32(size * 3)))) size = 0;
            for (uint64_t i = 0; i < size; ++i)
                cover[i] = uint8_t((pixels[3*i] + pixels[3*i+1] + pixels[3*i+2] + 1) / 3);
            free(pixels);
        }
    }
    release(analysis);
    return size;
}

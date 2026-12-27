// The pictures of the menu, in the program itself: Blood has no way to embed a file yet.
#include <stdint.h>

static const uint8_t arrow[] = {
#embed "art/arrow.png"
};
static const uint8_t disc[] = {
#embed "art/disc.png"
};
static const uint8_t dock[] = {
#embed "art/dock.png"
};
static const uint8_t twin[] = {
#embed "art/twin.png"
};
static const uint8_t house[] = {
#embed "art/house.png"
};
static const uint8_t lines[] = {
#embed "art/lines.png"
};
static const uint8_t mail[] = {
#embed "art/mail.png"
};
static const uint8_t options[] = {
#embed "art/options.png"
};
static const uint8_t sd[] = {
#embed "art/sd.png"
};

static const uint8_t hand_point[] = {
#embed "art/pointer.png"
};
static const uint8_t hand_select[] = {
#embed "art/select.png"
};
static const uint8_t hand_press[] = {
#embed "art/pressed.png"
};

static const struct { const uint8_t *data; uint64_t size; } all[] = {
    {arrow, sizeof arrow}, {disc, sizeof disc}, {dock, sizeof dock}, {twin, sizeof twin}, {house, sizeof house},
    {lines, sizeof lines}, {mail, sizeof mail}, {options, sizeof options}, {sd, sizeof sd},
    {hand_point, sizeof hand_point}, {hand_select, sizeof hand_select}, {hand_press, sizeof hand_press},
};

// The bytes of a picture, or zero past the last.
uint64_t rewiind_art_size(uint64_t index) { return index < sizeof all / sizeof all[0] ? all[index].size : 0; }

// Copies a picture, if there is room for it.
void rewiind_art_copy(uint64_t index, uint8_t *file, uint64_t room) {
    uint64_t size = rewiind_art_size(index);
    if (size && size <= room) __builtin_memcpy(file, all[index].data, size);
}

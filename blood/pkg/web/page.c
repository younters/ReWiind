// The page's functions under the module name that web/machine.mjs gives them, which Blood has no
// way to write; the one word that lives between exported calls, since Blood has no statics; and the exports
// whose arguments or names Blood cannot give.

#include <stddef.h>
#include <stdint.h>

// Elsewhere only the package's tests run, which use none of this.
#ifdef __wasm__

#define IMPORT(name) __attribute__((import_module("rewiind"), import_name(#name)))
#define EXPORT(name) __attribute__((export_name(#name))) name

IMPORT(open_file) int32_t page_open_file(const uint8_t *name, uint32_t length);
IMPORT(file_size) int64_t page_file_size(int32_t file);
IMPORT(read_file) int32_t page_read_file(int32_t file, uint64_t offset, uint8_t *output, uint32_t length);
IMPORT(send) int32_t page_send(uint32_t kind, const uint8_t *data, uint32_t length);
IMPORT(input) int32_t page_input(uint32_t index, uint8_t *output);
IMPORT(frame) void page_frame(uint32_t width, uint32_t height, uint32_t flags, const uint8_t *rgb, uint32_t length, double cycle);
IMPORT(audio) void page_audio(uint32_t rate, const int16_t *samples);
IMPORT(rumble) void page_rumble(uint32_t mask);
IMPORT(render_submit) uint32_t page_render_submit(uint32_t kind, const uint8_t *data, uint32_t length);
IMPORT(render_receive) void page_render_receive(uint8_t *output, uint32_t length);
IMPORT(hid_read) int32_t page_hid_read(uint8_t *output, uint32_t length);
IMPORT(hid_write) int32_t page_hid_write(uint32_t device, uint32_t id, const uint8_t *data, uint32_t length);
IMPORT(clock_ms) double page_clock_ms(void);
IMPORT(observed_pixels) int32_t page_observed_pixels(uint8_t *output, uint32_t length);
IMPORT(host_controller) int32_t page_host_controller(uint32_t port, uint64_t field, uint64_t time, uint8_t *output);
IMPORT(host_remote) uint32_t page_host_remote(uint32_t index, uint64_t field, uint64_t time);
IMPORT(host_remote_extension) int32_t page_host_remote_extension(uint32_t index, uint64_t field);
IMPORT(host_picture_settings) void page_host_picture_settings(uint64_t field, uint32_t bits);
IMPORT(host_mouse_remote_connection) void page_host_mouse_remote_connection(uint32_t connected);
IMPORT(host_remote_output) void page_host_remote_output(uint32_t index, uint32_t leds, uint32_t rumble);
IMPORT(host_rumble) void page_host_rumble(uint32_t channel, uint32_t mode);
IMPORT(host_switches) uint32_t page_host_switches(void);
IMPORT(host_audio) void page_host_audio(uint64_t time, uint32_t rate, const int16_t *samples);
IMPORT(host_present) void page_host_present(const uint64_t *header, const uint8_t *rgb, uint32_t length);
IMPORT(host_window_aspect) void page_host_window_aspect(uint32_t wide);
IMPORT(host_yield_requested) int32_t page_host_yield_requested(void);
IMPORT(host_log) void page_host_log(uint32_t kind, const uint8_t *text, uint32_t length);
IMPORT(host_wii_storage) uint32_t page_host_wii_storage(void);
IMPORT(host_reply) void page_host_reply(uint8_t *output, uint32_t length);

int32_t rewiind_web_open(const uint8_t *name, size_t length) { return page_open_file(name, length); }
int64_t rewiind_web_size(int32_t file) { return page_file_size(file); }
int32_t rewiind_web_read(int32_t file, uint64_t offset, uint8_t *output, size_t length) {
    return page_read_file(file, offset, output, length);
}
int32_t rewiind_web_send(uint32_t kind, const uint8_t *data, size_t length) { return page_send(kind, data, length); }
int32_t rewiind_web_input(uint32_t index, uint8_t *output, size_t length) {
    // The page writes one entry (web/shared.mjs).
    return length == 52 ? page_input(index, output) : 0;
}
void rewiind_web_frame(uint32_t width, uint32_t height, uint32_t flags, const uint8_t *rgb, size_t length, double cycle) {
    page_frame(width, height, flags, rgb, length, cycle);
}
void rewiind_web_audio(uint32_t rate, const int16_t *samples, size_t count) { if (count == 16) page_audio(rate, samples); }
void rewiind_web_rumble(uint32_t mask) { page_rumble(mask); }
uint32_t rewiind_web_submit(uint32_t kind, const uint8_t *data, size_t length) { return page_render_submit(kind, data, length); }
void rewiind_web_receive(uint8_t *output, size_t length) { page_render_receive(output, length); }
int32_t rewiind_web_hid_read(uint8_t *output, size_t length) { return page_hid_read(output, length); }
int32_t rewiind_web_hid_write(uint32_t device, uint32_t id, const uint8_t *data, size_t length) {
    return page_hid_write(device, id, data, length);
}
double rewiind_web_clock(void) { return page_clock_ms(); }
int32_t rewiind_web_observed(uint8_t *output, size_t length) { return page_observed_pixels(output, length); }

int32_t rewiind_web_pad(uint32_t port, uint64_t field, uint64_t time, uint8_t *output, size_t length) {
    return length == 10 ? page_host_controller(port, field, time, output) : 0;
}
uint32_t rewiind_web_remote(uint32_t index, uint64_t field, uint64_t time) { return page_host_remote(index, field, time); }
int32_t rewiind_web_accessory(uint32_t index, uint64_t field) { return page_host_remote_extension(index, field); }
void rewiind_web_view(uint64_t field, uint32_t bits) { page_host_picture_settings(field, bits); }
void rewiind_web_mouse(uint32_t connected) { page_host_mouse_remote_connection(connected); }
void rewiind_web_light(uint32_t index, uint32_t leds, uint32_t rumble) { page_host_remote_output(index, leds, rumble); }
void rewiind_web_drive(uint32_t port, uint32_t mode) { page_host_rumble(port, mode); }
uint32_t rewiind_web_switches(void) { return page_host_switches(); }
void rewiind_web_sound(uint64_t time, uint32_t rate, const int16_t *samples, size_t count) { if (count == 16) page_host_audio(time, rate, samples); }
void rewiind_web_present(const uint64_t *header, size_t words, const uint8_t *rgb, size_t length) {
    if (words == 6) page_host_present(header, rgb, length);
}
void rewiind_web_shape(uint32_t wide) { page_host_window_aspect(wide); }
int32_t rewiind_web_wants_control(void) { return page_host_yield_requested(); }
void rewiind_web_log(uint32_t kind, const uint8_t *text, size_t length) { page_host_log(kind, text, length); }
uint32_t rewiind_web_storage(void) { return page_host_wii_storage(); }
void rewiind_web_take_reply(uint8_t *output, size_t length) { page_host_reply(output, length); }

// nod reads the disc through these two (crates/nod-ffi).
int32_t rewiind_page_read(uint64_t file, uint64_t offset, uint8_t *output, size_t length) {
    int64_t size = page_file_size((int32_t)file);
    if (size < 0) return 2;
    if (offset > (uint64_t)size || length > (uint64_t)size - offset) return 1;
    return page_read_file((int32_t)file, offset, output, length) == 0 ? 0 : 2;
}
int32_t rewiind_page_size(uint64_t file, uint64_t *size) {
    int64_t found = page_file_size((int32_t)file);
    if (found < 0) return 2;
    *size = (uint64_t)found;
    return 0;
}

// The game's descriptor (spec 01b), from the objects that are linked in.
extern const uint8_t rewiind_game[];
uint64_t rewiind_web_game(void) { return (uint64_t)(uintptr_t)rewiind_game; }

// Its list of sections whose addresses its code takes from the console (blood/pkg/recompiler/moving.blood), if it has
// one, and the word that tells the code where a record has them.
extern const uint8_t rewiind_module_places[] __attribute__((weak));
uint64_t rewiind_web_places(void) { return (uint64_t)(uintptr_t)rewiind_module_places; }
uint64_t rewiind_places_word;

static uint64_t host;
uint64_t rewiind_web_host(void) { return host; }
void rewiind_web_keep_host(uint64_t handle) { host = handle; }

static uint64_t run;
uint64_t rewiind_web_run(void) { return run; }
void rewiind_web_keep_run(uint64_t handle) { run = handle; }

static uint64_t meeting;
uint64_t rewiind_web_meeting(void) { return meeting; }
void rewiind_web_keep_meeting(uint64_t handle) { meeting = handle; }

static uint64_t letter;
uint64_t rewiind_web_letter(void) { return letter; }
void rewiind_web_keep_letter(uint64_t handle) { letter = handle; }

uint64_t rewiind_machine_address(const void *items, size_t count) {
    (void)count;
    return (uint64_t)(uintptr_t)items;
}
uint64_t rewiind_machine_record_address(const void *record) { return (uint64_t)(uintptr_t)record; }

// The regions that this file of the game lacks (blood/pkg/recompiler/start_file.blood).
extern const uint8_t rewiind_play_away[] __attribute__((weak));
uint64_t rewiind_web_away(void) { return (uint64_t)(uintptr_t)rewiind_play_away; }

// The function that stands in for a region without code, as the number that indirect calls take.
extern uint32_t rewiind_web_unbound(void *record, uint32_t block, uint64_t deadline, uint32_t depth);
uint64_t rewiind_web_unbound_address(void) { return (uint64_t)(uintptr_t)rewiind_web_unbound; }

// Builds with profiled tiers let the page compile the direct functions early.
extern void warm_direct_regions(void) __attribute__((weak));
void EXPORT(rewiind_warm_profile)(void) { if (warm_direct_regions) warm_direct_regions(); }
int EXPORT(rewiind_has_warm_profile)(void) { return warm_direct_regions != 0; }

#endif

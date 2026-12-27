// Windows exposes paired Remotes through HID. The same driver as on Linux
// handles the reports, pairing of accessories and MotionPlus state.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <SDL3/SDL.h>
#include <SDL3/SDL_hidapi.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

enum { CONNECTED = 1, REPORT, DISCONNECTED, SLOTS = 4 };

typedef struct {
    SDL_hid_device *device;
    char *path;
    uint32_t id;
    uint16_t product;
    bool announced, gone;
} Remote;

typedef struct {
    Remote slots[SLOTS];
    uint64_t scan_at;
    uint32_t last;
    unsigned next;
} Search;

static void release_remote(Remote *r) {
    if (r->device) SDL_hid_close(r->device);
    SDL_free(r->path);
    *r = (Remote){0};
}

uint64_t rewiind_desktop_hid_start(void) {
    if (SDL_hid_init() < 0) return 0;
    Search *s = calloc(1, sizeof *s);
    if (!s) SDL_hid_exit();
    return (uintptr_t)s;
}

void rewiind_desktop_hid_stop(uint64_t handle) {
    Search *s = (Search *)(uintptr_t)handle;
    if (!s) return;
    for (unsigned i = 0; i < SLOTS; ++i) release_remote(&s->slots[i]);
    free(s);
    SDL_hid_exit();
}

static void scan(Search *s) {
    SDL_hid_device_info *list = SDL_hid_enumerate(0x057e, 0);
    for (SDL_hid_device_info *it = list; it; it = it->next) {
        if (!it->path || (it->product_id != 0x0306 && it->product_id != 0x0330)) continue;
        if (it->bus_type != SDL_HID_API_BUS_BLUETOOTH && it->bus_type != SDL_HID_API_BUS_UNKNOWN) continue;
        // The Wii U Pro Controller shares the product ID of a Remote Plus.
        if (it->product_string && wcsstr(it->product_string, L"RVL-CNT-01-UC")) continue;
        Remote *slot = NULL;
        for (unsigned i = 0; i < SLOTS; ++i) {
            Remote *r = &s->slots[i];
            if (r->path && !strcmp(it->path, r->path)) { slot = NULL; break; }
            if (!r->device && !slot) slot = r;
        }
        if (!slot) continue;
        char *path = SDL_strdup(it->path);
        if (!path) continue;
        SDL_hid_device *device = SDL_hid_open_path(path);
        if (!device) { SDL_free(path); continue; }
        *slot = (Remote){.device = device, .path = path, .id = ++s->last, .product = it->product_id};
    }
    SDL_hid_free_enumeration(list);
}

static Remote *find_remote(Search *s, uint32_t id) {
    if (!s) return NULL;
    for (unsigned i = 0; i < SLOTS; ++i)
        if (s->slots[i].device && s->slots[i].id == id) return &s->slots[i];
    return NULL;
}

void rewiind_desktop_hid_forget(uint64_t handle, uint32_t id) {
    Remote *r = find_remote((Search *)(uintptr_t)handle, id);
    if (r) release_remote(r);
}

bool rewiind_desktop_hid_send(uint64_t handle, uint32_t id, const uint8_t *packet, size_t count) {
    Remote *r = find_remote((Search *)(uintptr_t)handle, id);
    return r && !r->gone && count && SDL_hid_write(r->device, packet, count) >= (int)count;
}

int32_t rewiind_desktop_hid_poll(uint64_t handle, uint32_t *line, uint8_t *data, size_t capacity, uint64_t *length) {
    Search *s = (Search *)(uintptr_t)handle;
    *length = 0;
    if (!s || capacity < 64) return 0;
    uint64_t now = GetTickCount64();
    if (now >= s->scan_at) {
        s->scan_at = now + 2000;
        scan(s);
    }
    for (unsigned i = 0; i < SLOTS; ++i) {
        unsigned index = s->next++ % SLOTS;
        Remote *r = &s->slots[index];
        if (!r->device || r->gone) continue;
        *line = r->id;
        if (!r->announced) {
            r->announced = true;
            const char *name = r->product == 0x0330 ? "Nintendo RVL-CNT-01-TR" : "Nintendo RVL-CNT-01";
            size_t used = strlen(name) + 1;
            memcpy(data, name, used);
            // Identify the connection locally without disclosing a hardware address.
            data[used] = '1' + index;
            *length = used + 1;
            return CONNECTED;
        }
        int got = SDL_hid_read_timeout(r->device, data, capacity, 0);
        if (got < 0) { r->gone = true; return DISCONNECTED; }
        if (got > 0) { *length = (uint64_t)got; return REPORT; }
    }
    return 0;
}

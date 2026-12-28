// Native menus run on the window thread. The values cross the boundary in file_menu.blood.
#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

enum { RW_LIBRARY = 1, RW_WII, RW_OUR_HOME, RW_GAME_HOME, RW_CLOSE, RW_DISPLAY, RW_CONTROLLERS };
enum { RW_NO_MAIN, RW_MAIN_LIBRARY, RW_MAIN_WII, RW_ADD, RW_ADDING };
enum { RW_MAIN_MASK = 7, RW_HOME_LIBRARY = 8, RW_HOME_GAME = 16, RW_LOCKED = 32, RW_HAS_DISPLAY = 64 };

static const char rw_about[] =
    "ReWiind recompiles GameCube and Wii games for desktop and browser.\n"
    "Bring your own disc images.\n\n"
    "© 2026 younters · MIT License";
static const char rw_site[] = "https://github.com/younters/ReWiind";

// Keep the selector, labels and checkmarks consistent on every desktop.
typedef struct {
    const char *label;
    int command;
    bool selected;
} RWItem;

typedef struct {
    const char *heading;
    RWItem items[2];
} RWSection;

static inline RWSection rw_main_section(uint32_t state) {
    int main = state & RW_MAIN_MASK;
    return (RWSection){
        main ? "Home Screen" : NULL,
        {{"ReWiind Library", RW_LIBRARY, main != RW_MAIN_WII},
         {main == RW_ADD ? "Add Wii Menu…" : main == RW_ADDING ? "Show Installation Progress…" : "Wii Menu",
          RW_WII, main == RW_MAIN_WII}}
    };
}

static inline RWSection rw_home_section(uint32_t state) {
    return (RWSection){
        state & (RW_HOME_LIBRARY | RW_HOME_GAME) ? "HOME Button in Games" : NULL,
        {{"ReWiind HOME Menu", RW_OUR_HOME, (state & RW_HOME_LIBRARY) != 0},
         {"Wii HOME Menu", RW_GAME_HOME, (state & RW_HOME_GAME) != 0}}
    };
}

static const unsigned char rw_icon[] = {
#embed "../../../docs/brand/app-icon.png"
};

// These remain readable offline, even when the executable is moved out of its package.
static const char rw_mit[] = {
#embed "../../../LICENSE" suffix(,)
    0
};
static const char rw_ppc[] = {
#embed "../ppc/LICENSE-ppc750cl" suffix(,)
    0
};
static const char rw_object[] = {
#embed "../codegen/LICENSE-object" suffix(,)
    0
};
static const char rw_nod[] = {
#embed "../../../crates/nod-ffi/LICENSE-nod" suffix(,)
    0
};
static const char rw_inter[] = {
#embed "../letters/font/Inter-LICENSE.txt" suffix(,)
    0
};

static const char rw_h264[] = {
#embed "../cafe/movie/h264/LICENSE-rust_h264" suffix(,)
    0
};
static const char rw_hack[] = {
#embed "../cafe/platform/Hack-LICENSE.txt" suffix(,)
    0
};

static const struct { const char *title, *text; } rw_notices[] = {
    {"ReWiind", rw_mit},
    {"AMD FidelityFX Super Resolution 1.0", "Copyright (c) 2021 Advanced Micro Devices, Inc. All rights reserved.\nDistributed under the MIT License above."},
    {"PowerPC instruction table", rw_ppc},
    {"Object file layout", rw_object},
    {"Disc access (nod)", rw_nod},
    {"Inter Medium", rw_inter},
    {"H.264 decoding (rust_h264)", rw_h264},
    {"Hack Regular", rw_hack},
    {"Other dependencies", "For SDL3 and other dependencies, see the licenses included with your download or NOTICE.md in the source repository."},
};

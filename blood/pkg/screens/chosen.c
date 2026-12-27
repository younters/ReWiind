// Files and folders that the player chose in the system's own dialog, or dropped on the home window. The system tells
// of both by a call into the program, on the Mac by a block or a method, so they arrive here and wait for `take_picks`.
// Each is a letter for what it is, the path, and a zero.
#if !defined(__wasm__)
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static char *waiting;
/// Of it, `whole` bytes are of dialogs and drops that are over.
static size_t length, whole;

static void leave(char kind, const char *text) {
    size_t more = strlen(text) + 2;
    pthread_mutex_lock(&lock);
    char *longer = realloc(waiting, length + more);
    if (longer) {
        waiting = longer;
        waiting[length] = kind;
        memcpy(waiting + length + 1, text, more - 1);
        length += more;
        if (kind == 'z' || kind == 'e') whole = length;
    }
    pthread_mutex_unlock(&lock);
}

/// Takes all of it if there is room, and says how long it is. With no room it stays.
int64_t alchemii_screens_take_chosen(uint8_t *to, int64_t room) {
    pthread_mutex_lock(&lock);
    int64_t size = (int64_t)whole;
    if (size > 0 && size <= room) {
        memcpy(to, waiting, whole);
        length -= whole;
        memmove(waiting, waiting + whole, length);
        whole = 0;
    }
    pthread_mutex_unlock(&lock);
    return size;
}

/// A file of a drop that SDL tells of by events, or the end of the drop.
void alchemii_screens_leave_drop(uint64_t path) { if (path) leave('f', (const char *)(uintptr_t)path); else leave('z', ""); }

/// SDL's `SDL_DialogFileCallback`. `kind` is the letter: 'f' for files, 'd' for a folder, 'm' for the Wii Menu's place,
/// 'b' and 'r' for a backup to write and to read.
static void dialog_done(void *kind, const char *const *paths, int filter) {
    (void)filter;
    if (!paths) { leave('e', ""); return; }
    for (; *paths; paths++) leave((char)(intptr_t)kind, *paths);
    leave('z', "");
}
uint64_t alchemii_screens_dialog_callback(void) { return (uint64_t)(uintptr_t)dialog_done; }

/// An `SDL_DialogFileFilter`, which has to stay until the dialog is over.
uint64_t alchemii_screens_dialog_filter(const char *name, const char *pattern) {
    static struct { const char *name; const char *pattern; } only;
    free((void *)only.name);
    free((void *)only.pattern);
    only.name = strdup(name);
    only.pattern = strdup(pattern);
    return (uint64_t)(uintptr_t)&only;
}

#if defined(__APPLE__)
#include <objc/message.h>
#include <objc/runtime.h>

#define SEND(type, ...) ((type(*)(id, SEL, ##__VA_ARGS__))objc_msgSend)
static SEL named(const char *name) { return sel_registerName(name); }
static id class_of(const char *name) { return (id)objc_getClass(name); }
static id text_of(const char *text) { return SEND(id, const char *)(class_of("NSString"), named("stringWithUTF8String:"), text); }

static void leave_urls(char kind, id urls) {
    unsigned long count = SEND(unsigned long)(urls, named("count"));
    for (unsigned long i = 0; i < count; i++) {
        id path = SEND(id)(SEND(id, unsigned long)(urls, named("objectAtIndex:"), i), named("path"));
        if (path) leave(kind, SEND(const char *)(path, named("UTF8String")));
    }
}

/// Opens the panel without waiting for it. `endings`: those of the files, with a space between, or none for a folder.
/// `letter`: as above.
void alchemii_screens_open_panel(const char *title, const char *endings, int32_t letter) {
    id panel = SEND(id)(class_of("NSOpenPanel"), named("openPanel"));
    char kind = (char)letter;
    BOOL files = *endings != 0;
    SEND(void, BOOL)(panel, named("setCanChooseFiles:"), files);
    SEND(void, BOOL)(panel, named("setCanChooseDirectories:"), !files);
    SEND(void, BOOL)(panel, named("setAllowsMultipleSelection:"), kind == 'f');
    // The panel of today has no title bar.
    SEND(void, id)(panel, named("setMessage:"), text_of(title));
    if (files) {
        id list = SEND(id, id)(text_of(endings), named("componentsSeparatedByString:"), text_of(" "));
        SEND(void, id)(panel, named("setAllowedFileTypes:"), list);
    }
    SEND(void, void (^)(long))(panel, named("beginWithCompletionHandler:"), ^(long answer) {
        if (answer == 1) leave_urls(kind, SEND(id)(panel, named("URLs")));
        leave('z', "");
    });
}

/// Asks where a file is to go, called `name` at first.
void alchemii_screens_save_panel(const char *title, const char *name, const char *ending) {
    id panel = SEND(id)(class_of("NSSavePanel"), named("savePanel"));
    SEND(void, id)(panel, named("setMessage:"), text_of(title));
    SEND(void, id)(panel, named("setNameFieldStringValue:"), text_of(name));
    id list = SEND(id, id)(class_of("NSArray"), named("arrayWithObject:"), text_of(ending));
    SEND(void, id)(panel, named("setAllowedFileTypes:"), list);
    SEND(void, void (^)(long))(panel, named("beginWithCompletionHandler:"), ^(long answer) {
        id path = answer == 1 ? SEND(id)(SEND(id)(panel, named("URL")), named("path")) : NULL;
        if (path) leave('b', SEND(const char *)(path, named("UTF8String")));
        leave('z', "");
    });
}

static unsigned long dragged_in(id self, SEL own, id drag) { (void)self; (void)own; (void)drag; return 1; }
static BOOL dropped(id self, SEL own, id drag) {
    (void)self; (void)own;
    id board = SEND(id)(drag, named("draggingPasteboard"));
    id classes = SEND(id, id)(class_of("NSArray"), named("arrayWithObject:"), class_of("NSURL"));
    id urls = SEND(id, id, id)(board, named("readObjectsForClasses:options:"), classes, NULL);
    if (!urls) return NO;
    leave_urls('f', urls);
    leave('z', "");
    return YES;
}

/// Lets files be dropped on a window: its delegate is asked about them.
void alchemii_screens_take_drops(uint64_t window) {
    static id taker;
    if (!taker) {
        Class made = objc_allocateClassPair(objc_getClass("NSObject"), "AlchemiiDrops", 0);
        if (!made) return;
        class_addMethod(made, named("draggingEntered:"), (IMP)dragged_in, "Q@:@");
        class_addMethod(made, named("performDragOperation:"), (IMP)dropped, "c@:@");
        objc_registerClassPair(made);
        taker = SEND(id)((id)made, named("new"));
    }
    id files = SEND(id, id)(class_of("NSArray"), named("arrayWithObject:"), text_of("public.file-url"));
    SEND(void, id)((id)(uintptr_t)window, named("setDelegate:"), taker);
    SEND(void, id)((id)(uintptr_t)window, named("registerForDraggedTypes:"), files);
}
#else
// Never called: other systems have SDL's dialog and its events.
void alchemii_screens_open_panel(const char *title, const char *endings, int32_t letter) { (void)title; (void)endings; (void)letter; }
void alchemii_screens_save_panel(const char *title, const char *name, const char *ending) { (void)title; (void)name; (void)ending; }
void alchemii_screens_take_drops(uint64_t window) { (void)window; }
#endif
#endif

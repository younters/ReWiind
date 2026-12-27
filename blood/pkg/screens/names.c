// The controls of the menu and of HOME, for a screen reader: the system sees one picture, so it is told where each
// control is and what it is called. It presses one by its middle, which waits here for `take_press`.
#include <stdint.h>
#if defined(__APPLE__)
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>

#define SEND(type, ...) ((type(*)(id, SEL, ##__VA_ARGS__))objc_msgSend)
typedef struct { double x, y, w, h; } Rect;
/// Each has x, y, width and height, from the window's top left in points, and its name with a zero.
typedef struct { uint64_t count; double height; float *places; char *names; } Told;

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static int is_pressed;
static float pressed[2];
static ptrdiff_t middle_at;

static SEL named(const char *name) { return sel_registerName(name); }
static id class_of(const char *name) { return (id)objc_getClass(name); }
static id text_of(const char *text) { return SEND(id, const char *)(class_of("NSString"), named("stringWithUTF8String:"), text); }

static BOOL perform_press(id self, SEL own) {
    (void)own;
    pthread_mutex_lock(&lock);
    memcpy(pressed, (char *)self + middle_at, sizeof pressed);
    is_pressed = 1;
    pthread_mutex_unlock(&lock);
    return YES;
}

static Class control_class(void) {
    static Class made;
    if (made) return made;
    Class new = objc_allocateClassPair(objc_getClass("NSAccessibilityElement"), "AlchemiiControl", 0);
    if (!new) return NULL;
    class_addIvar(new, "middle", sizeof pressed, 2, "[2f]");
    class_addMethod(new, named("accessibilityPerformPress"), (IMP)perform_press, "c@:");
    objc_registerClassPair(new);
    middle_at = ivar_getOffset(class_getInstanceVariable(new, "middle"));
    return made = new;
}

/// On the main thread. Each program has one window.
static void show_names(void *what) {
    Told *told = what;
    id app = SEND(id)(class_of("NSApplication"), named("sharedApplication"));
    id windows = SEND(id)(app, named("windows")), view = NULL;
    for (unsigned long i = 0; i < SEND(unsigned long)(windows, named("count")) && !view; i++) {
        id window = SEND(id, unsigned long)(windows, named("objectAtIndex:"), i);
        if (SEND(BOOL)(window, named("isVisible"))) view = SEND(id)(window, named("contentView"));
    }
    // It may not show yet.
    if (!view && SEND(unsigned long)(windows, named("count"))) view = SEND(id)(SEND(id, unsigned long)(windows, named("objectAtIndex:"), 0), named("contentView"));
    Class class = control_class();
    if (view && class) {
        id all = SEND(id)(class_of("NSMutableArray"), named("array"));
        BOOL flipped = SEND(BOOL)(view, named("isFlipped"));
        const char *name = told->names;
        for (uint64_t i = 0; i < told->count; i++, name += strlen(name) + 1) {
            const float *p = told->places + 4 * i;
            id one = SEND(id)(SEND(id)((id)class, named("new")), named("autorelease"));
            float middle[2] = { p[0] + p[2] / 2, p[1] + p[3] / 2 };
            memcpy((char *)one + middle_at, middle, sizeof middle);
            SEND(void, id)(one, named("setAccessibilityRole:"), text_of("AXButton"));
            SEND(void, id)(one, named("setAccessibilityLabel:"), text_of(name));
            SEND(void, id)(one, named("setAccessibilityParent:"), view);
            Rect r = { p[0], flipped ? p[1] : told->height - p[1] - p[3], p[2], p[3] };
            SEND(void, Rect)(one, named("setAccessibilityFrameInParentSpace:"), r);
            SEND(void, id)(all, named("addObject:"), one);
        }
        SEND(void, id)(view, named("setAccessibilityChildren:"), all);
        void (*post)(id, id) = (void (*)(id, id))dlsym(RTLD_DEFAULT, "NSAccessibilityPostNotification");
        if (post) post(view, text_of("AXLayoutChanged"));
    }
    free(told->places);
    free(told->names);
    free(told);
}

/// Instead of all that were told before. From any thread.
void alchemii_screens_tell_names(const uint8_t *names, uint64_t length, const float *places, uint64_t count, double height) {
    Told *told = malloc(sizeof *told);
    *told = (Told){ count, height, malloc(count * 16 + 1), malloc(length + 1) };
    memcpy(told->places, places, count * 16);
    memcpy(told->names, names, length);
    told->names[length] = 0;
    dispatch_async_f(dispatch_get_main_queue(), told, show_names);
}

/// Where a screen reader pressed since the last call, if it did.
int32_t alchemii_screens_take_press(float *to) {
    pthread_mutex_lock(&lock);
    int32_t was = is_pressed;
    if (was) memcpy(to, pressed, sizeof pressed);
    is_pressed = 0;
    pthread_mutex_unlock(&lock);
    return was;
}
#else
void alchemii_screens_tell_names(const uint8_t *names, uint64_t length, const float *places, uint64_t count, double height) { (void)names; (void)length; (void)places; (void)count; (void)height; }
int32_t alchemii_screens_take_press(float *to) { (void)to; return 0; }
#endif

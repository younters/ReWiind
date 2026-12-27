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
int64_t rewiind_screens_take_chosen(uint8_t *to, int64_t room) {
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
void rewiind_screens_leave_drop(uint64_t path) { if (path) leave('f', (const char *)(uintptr_t)path); else leave('z', ""); }

/// SDL's `SDL_DialogFileCallback`. `kind` is the letter: 'f' for files, 'd' for a folder, 'm' for the Wii Menu's place,
/// 'b' and 'r' for a backup to write and to read.
static void dialog_done(void *kind, const char *const *paths, int filter) {
    (void)filter;
    if (!paths) { leave('e', ""); return; }
    for (; *paths; paths++) leave((char)(intptr_t)kind, *paths);
    leave('z', "");
}
uint64_t rewiind_screens_dialog_callback(void) { return (uint64_t)(uintptr_t)dialog_done; }

/// An `SDL_DialogFileFilter`, which has to stay until the dialog is over.
uint64_t rewiind_screens_dialog_filter(const char *name, const char *pattern) {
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
void rewiind_screens_open_panel(const char *title, const char *endings, int32_t letter) {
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
void rewiind_screens_save_panel(const char *title, const char *name, const char *ending) {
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
void rewiind_screens_take_drops(uint64_t window) {
    static id taker;
    if (!taker) {
        Class made = objc_allocateClassPair(objc_getClass("NSObject"), "ReWiindDrops", 0);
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
#elif defined(__linux__)
#include <gtk/gtk.h>

extern GtkWidget *rewiind_desktop_view(void);

static void chosen(GtkNativeDialog *panel, int response, gpointer data) {
    if (response == GTK_RESPONSE_ACCEPT) {
        GSList *paths = gtk_file_chooser_get_filenames(GTK_FILE_CHOOSER(panel));
        for (GSList *p = paths; p; p = p->next) leave(GPOINTER_TO_INT(data), p->data);
        g_slist_free_full(paths, g_free);
    }
    leave('z', "");
    g_object_unref(panel);
}

static void choose(const char *title, const char *endings, const char *name, int kind) {
    GtkWindow *parent = GTK_WINDOW(gtk_widget_get_toplevel(rewiind_desktop_view()));
    GtkFileChooserAction action = name ? GTK_FILE_CHOOSER_ACTION_SAVE :
        *endings ? GTK_FILE_CHOOSER_ACTION_OPEN : GTK_FILE_CHOOSER_ACTION_SELECT_FOLDER;
    GtkFileChooserNative *panel = gtk_file_chooser_native_new(title, parent, action, NULL, NULL);
    GtkFileChooser *chooser = GTK_FILE_CHOOSER(panel);
    gtk_native_dialog_set_modal(GTK_NATIVE_DIALOG(panel), TRUE);
    gtk_file_chooser_set_select_multiple(chooser, kind == 'f');
    if (name) {
        gtk_file_chooser_set_current_name(chooser, name);
        gtk_file_chooser_set_do_overwrite_confirmation(chooser, TRUE);
    }
    if (*endings) {
        GtkFileFilter *filter = gtk_file_filter_new();
        gtk_file_filter_set_name(filter, kind == 'b' || kind == 'r' ? "ReWiind backup" : "Game discs");
        gchar **list = g_strsplit(endings, " ", -1);
        for (gchar **ext = list; *ext; ++ext) {
            GString *pattern = g_string_new("*.");
            for (char *p = *ext; *p; p++) {
                if (g_ascii_isalpha(*p)) g_string_append_printf(pattern, "[%c%c]", g_ascii_tolower(*p), g_ascii_toupper(*p));
                else g_string_append_c(pattern, *p);
            }
            gtk_file_filter_add_pattern(filter, pattern->str);
            g_string_free(pattern, TRUE);
        }
        g_strfreev(list);
        gtk_file_chooser_add_filter(chooser, filter);
    }
    g_signal_connect(panel, "response", G_CALLBACK(chosen), GINT_TO_POINTER(kind));
    gtk_native_dialog_show(GTK_NATIVE_DIALOG(panel));
}

void rewiind_screens_open_panel(const char *title, const char *endings, int32_t letter) {
    choose(title, endings, NULL, letter);
}

void rewiind_screens_save_panel(const char *title, const char *name, const char *ending) {
    choose(title, ending, name, 'b');
}

static void dropped(GtkWidget *view, GdkDragContext *context, int x, int y,
                    GtkSelectionData *selection, unsigned info, unsigned time, gpointer data) {
    gchar **uris = gtk_selection_data_get_uris(selection);
    if (!uris) return;
    for (gchar **uri = uris; *uri; uri++) {
        char *path = g_filename_from_uri(*uri, NULL, NULL);
        if (path) leave('f', path);
        g_free(path);
    }
    g_strfreev(uris);
    leave('z', "");
}

void rewiind_screens_take_drops(uint64_t window) {
    GtkWidget *view = rewiind_desktop_view();
    GtkTargetEntry target = {"text/uri-list", 0, 0};
    gtk_drag_dest_set(view, GTK_DEST_DEFAULT_ALL, &target, 1, GDK_ACTION_COPY);
    g_signal_connect(view, "drag-data-received", G_CALLBACK(dropped), NULL);
}
#else
// Other platforms use SDL's file dialog and drop events.
void rewiind_screens_open_panel(const char *title, const char *endings, int32_t letter) { (void)title; (void)endings; (void)letter; }
void rewiind_screens_save_panel(const char *title, const char *name, const char *ending) { (void)title; (void)name; (void)ending; }
void rewiind_screens_take_drops(uint64_t window) { (void)window; }
#endif
#endif

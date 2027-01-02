// GTK owns the Linux window, native input and file drops. Vulkan renders to
// the drawing area. The controls and gamepads share the SDL event queue.
#include <gtk/gtk.h>
#include <dlfcn.h>
#include <gdk/gdkwayland.h>
#include <gdk/gdkx.h>
#include <SDL3/SDL.h>
#include <wayland-client.h>
#include "file_menu.h"
#include "status_linux.h"

typedef struct {
    GtkWidget *heading, *rows[2], *separator;
} MenuGroup;

static struct {
    GtkWidget *window, *menu, *view, *about, *licenses, *display, *controllers, *display_separator;
    RWStatus *status;
    struct wl_surface *child;
    struct wl_subsurface *surface;
    struct wl_proxy *idle_manager, *inhibitor;
    uint32_t flags, pending;
    bool updating, hidden_cursor, playing;
    MenuGroup main, home;
    bool held[SDL_SCANCODE_COUNT];
    char version[32];
} ui;

static void select_item(GtkMenuItem *item, gpointer value) {
    if (ui.updating) return;
    uint32_t command = GPOINTER_TO_UINT(value);
    if (GTK_IS_CHECK_MENU_ITEM(item)) {
        // Blood owns the preference. Restore the old check until it confirms the change.
        bool changed = gtk_check_menu_item_get_active(GTK_CHECK_MENU_ITEM(item));
        ui.updating = true;
        gtk_check_menu_item_set_active(GTK_CHECK_MENU_ITEM(item), !changed);
        ui.updating = false;
        if (!changed) return;
    }
    ui.pending = command;
}

static gboolean close_window(GtkWidget *widget, GdkEvent *event, gpointer data) {
    // The session gets a chance to save before the graphics surface goes away.
    ui.pending = RW_CLOSE;
    return TRUE;
}

static void information(GtkMenuItem *item, gpointer data) {
    if (!ui.about) {
        ui.about = gtk_about_dialog_new();
        GtkAboutDialog *about = GTK_ABOUT_DIALOG(ui.about);
        gtk_window_set_transient_for(GTK_WINDOW(about), GTK_WINDOW(ui.window));
        gtk_window_set_destroy_with_parent(GTK_WINDOW(about), TRUE);
        gtk_about_dialog_set_program_name(about, "ReWiind");
        gtk_about_dialog_set_version(about, ui.version);
        gtk_about_dialog_set_logo(about, gtk_window_get_icon(GTK_WINDOW(ui.window)));
        gtk_about_dialog_set_comments(about, rw_about);
        gtk_about_dialog_set_website(about, rw_site);
        gtk_about_dialog_set_website_label(about, "Project on GitHub");
        gtk_about_dialog_set_license(about, rw_mit);
        gtk_about_dialog_set_wrap_license(about, TRUE);
        g_signal_connect(about, "response", G_CALLBACK(gtk_widget_hide), NULL);
        g_signal_connect(about, "delete-event", G_CALLBACK(gtk_widget_hide_on_delete), NULL);
    }
    gtk_window_present(GTK_WINDOW(ui.about));
}

static void licenses(GtkMenuItem *item, gpointer data) {
    if (!ui.licenses) {
        ui.licenses = gtk_dialog_new_with_buttons("ReWiind Licenses", GTK_WINDOW(ui.window),
            GTK_DIALOG_DESTROY_WITH_PARENT, "_Close", GTK_RESPONSE_CLOSE, NULL);
        gtk_window_set_default_size(GTK_WINDOW(ui.licenses), 600, 460);
        GtkWidget *scroll = gtk_scrolled_window_new(NULL, NULL);
        GtkWidget *text = gtk_text_view_new();
        GtkTextView *view = GTK_TEXT_VIEW(text);
        gtk_text_view_set_editable(view, FALSE);
        gtk_text_view_set_wrap_mode(view, GTK_WRAP_WORD_CHAR);
        gtk_text_view_set_left_margin(view, 18);
        gtk_text_view_set_right_margin(view, 18);
        gtk_text_view_set_top_margin(view, 18);
        GtkTextBuffer *buffer = gtk_text_view_get_buffer(view);
        GtkTextTag *heading = gtk_text_buffer_create_tag(buffer, NULL, "weight", PANGO_WEIGHT_BOLD, "scale", 1.2, NULL);
        GtkTextIter end;
        gtk_text_buffer_get_end_iter(buffer, &end);
        for (size_t i = 0; i < G_N_ELEMENTS(rw_notices); i++) {
            gtk_text_buffer_insert_with_tags(buffer, &end, rw_notices[i].title, -1, heading, NULL);
            gtk_text_buffer_insert(buffer, &end, "\n\n", -1);
            gtk_text_buffer_insert(buffer, &end, rw_notices[i].text, -1);
            gtk_text_buffer_insert(buffer, &end, "\n\n", -1);
        }
        gtk_container_add(GTK_CONTAINER(scroll), text);
        gtk_box_pack_start(GTK_BOX(gtk_dialog_get_content_area(GTK_DIALOG(ui.licenses))), scroll, TRUE, TRUE, 0);
        g_signal_connect(ui.licenses, "response", G_CALLBACK(gtk_widget_hide), NULL);
        g_signal_connect(ui.licenses, "delete-event", G_CALLBACK(gtk_widget_hide_on_delete), NULL);
        gtk_widget_show_all(ui.licenses);
    }
    gtk_window_present(GTK_WINDOW(ui.licenses));
}

static GtkWidget *add_item(GtkWidget *menu, const char *name, GCallback handler, uint32_t action) {
    GtkWidget *item = gtk_menu_item_new_with_mnemonic(name);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), item);
    g_signal_connect(item, "activate", handler, GUINT_TO_POINTER(action));
    return item;
}

static void add_section(GtkWidget *menu, MenuGroup *group, uint32_t first) {
    group->heading = gtk_menu_item_new_with_label("");
    gtk_widget_set_sensitive(group->heading, FALSE);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), group->heading);
    for (int i = 0; i < 2; i++) {
        GtkWidget *row = gtk_check_menu_item_new_with_label("");
        group->rows[i] = row;
        gtk_check_menu_item_set_draw_as_radio(GTK_CHECK_MENU_ITEM(row), TRUE);
        gtk_menu_shell_append(GTK_MENU_SHELL(menu), row);
        g_signal_connect(row, "activate", G_CALLBACK(select_item), GUINT_TO_POINTER(first + i));
    }
    group->separator = gtk_separator_menu_item_new();
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), group->separator);
}

static void update_section(MenuGroup *group, RWSection section) {
    bool visible = section.heading != NULL;
    gtk_widget_set_visible(group->heading, visible);
    gtk_widget_set_visible(group->separator, visible);
    if (visible) gtk_menu_item_set_label(GTK_MENU_ITEM(group->heading), section.heading);
    for (int i = 0; i < 2; i++) {
        GtkWidget *row = group->rows[i];
        gtk_widget_set_visible(row, visible);
        if (!visible) continue;
        gtk_menu_item_set_label(GTK_MENU_ITEM(row), section.items[i].label);
        gtk_check_menu_item_set_active(GTK_CHECK_MENU_ITEM(row), section.items[i].selected);
        gtk_widget_set_sensitive(row, !(ui.flags & RW_LOCKED));
    }
}

void rewiind_desktop_file_menu(uint64_t handle, uint32_t flags) {
    if ((uintptr_t)ui.view != handle || ui.flags == flags) return;
    // GTK can still hold a grab on the menu after sending an action. Keep
    // the same widgets alive for the entire lifetime of this window.
    ui.updating = true;
    ui.flags = flags;
    update_section(&ui.main, rw_main_section(flags));
    update_section(&ui.home, rw_home_section(flags));
    gtk_widget_set_visible(ui.display, (flags & RW_HAS_DISPLAY) != 0);
    gtk_widget_set_sensitive(ui.display, !(flags & RW_LOCKED));
    gtk_widget_set_visible(ui.controllers, (flags & RW_HAS_DISPLAY) != 0);
    gtk_widget_set_sensitive(ui.controllers, !(flags & RW_LOCKED));
    gtk_widget_set_visible(ui.display_separator, (flags & RW_HAS_DISPLAY) != 0);
    ui.updating = false;
    rw_status_changed(ui.status);
}

static void release_keys(void) {
    for (int i = 0; i < SDL_SCANCODE_COUNT; ++i) {
        if (!ui.held[i]) continue;
        ui.held[i] = false;
        SDL_Event event = {.key = {.type = SDL_EVENT_KEY_UP, .scancode = i}};
        SDL_PushEvent(&event);
    }
}

static void opening(GtkWidget *menu, gpointer data) {
    release_keys();
}

static void install_menu(void) {
    GdkPixbufLoader *loader = gdk_pixbuf_loader_new();
    gdk_pixbuf_loader_set_size(loader, 96, 96);
    gdk_pixbuf_loader_write(loader, rw_icon, sizeof rw_icon, NULL);
    if (gdk_pixbuf_loader_close(loader, NULL))
        gtk_window_set_icon(GTK_WINDOW(ui.window), gdk_pixbuf_loader_get_pixbuf(loader));
    // Use the desktop's normal window decorations. F10 works without a tray.
    GtkWidget *menu = ui.menu = gtk_menu_new();
    gtk_menu_attach_to_widget(GTK_MENU(menu), ui.window, NULL);
    g_signal_connect(menu, "show", G_CALLBACK(opening), NULL);
    add_section(menu, &ui.main, RW_LIBRARY);
    add_section(menu, &ui.home, RW_OUR_HOME);
    ui.display = add_item(menu, "_Display Settings…", G_CALLBACK(select_item), RW_DISPLAY);
    ui.controllers = add_item(menu, "_Controllers…", G_CALLBACK(select_item), RW_CONTROLLERS);
    ui.display_separator = gtk_separator_menu_item_new();
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), ui.display_separator);
    add_item(menu, "_About ReWiind", G_CALLBACK(information), 0);
    add_item(menu, "_Licenses…", G_CALLBACK(licenses), 0);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), gtk_separator_menu_item_new());
    add_item(menu, "_Close Window", G_CALLBACK(select_item), RW_CLOSE);
    gtk_widget_show_all(menu);
    ui.status = rw_status_open(menu, gtk_window_get_icon(GTK_WINDOW(ui.window)));
    g_object_unref(loader);
}

static void pump(void) {
    // Do not wait for a second event loop, even while a dialog is open.
    while (g_main_context_iteration(NULL, FALSE)) {}
}

uint32_t rewiind_desktop_menu_command(uint64_t handle) {
    if ((uintptr_t)ui.view != handle) return 0;
    pump();
    uint32_t command = ui.pending;
    ui.pending = 0;
    return command;
}

// GTK owns this window and SDL has no video connection. Use the compositor's
// surface-scoped idle inhibitor on Wayland, including on desktops without a
// screen saver service. Both version 1 objects have a destroy request at 0.
static const struct wl_message idle_destroy[] = {{"destroy", "", NULL}};
static const struct wl_interface idle_token = {"zwp_idle_inhibitor_v1", 1, 1, idle_destroy, 0, NULL};
static const struct wl_interface *idle_args[] = {&idle_token, &wl_surface_interface};
static const struct wl_message idle_requests[] = {{"destroy", "", NULL}, {"create_inhibitor", "no", idle_args}};
static const struct wl_interface idle_manager = {"zwp_idle_inhibit_manager_v1", 1, 2, idle_requests, 0, NULL};

static void idle_drop(struct wl_proxy *proxy) {
    if (proxy) wl_proxy_marshal_flags(proxy, 0, NULL, 1, WL_MARSHAL_FLAG_DESTROY);
}

// Older compositors and X11 desktops. Never wait on the screen saver while
// playing. A late reply after focus changed must release its own cookie.
#define RW_SAVER "org.freedesktop.ScreenSaver"
static guint idle_generation, idle_cookie;
static GDBusConnection *idle_bus;
static void idle_release(GDBusConnection *bus, guint cookie) {
    g_dbus_connection_call(bus, RW_SAVER, "/org/freedesktop/ScreenSaver", RW_SAVER, "UnInhibit",
        g_variant_new("(u)", cookie), NULL, G_DBUS_CALL_FLAGS_NONE, -1, NULL, NULL, NULL);
    // Keep the connection alive until the message is on the wire, even when
    // a pause or window close drops our last reference immediately.
    g_dbus_connection_flush(bus, NULL, NULL, NULL);
}

static void idle_reply(GObject *source, GAsyncResult *result, gpointer data) {
    GDBusConnection *bus = G_DBUS_CONNECTION(source);
    GVariant *reply = g_dbus_connection_call_finish(bus, result, NULL);
    if (!reply) return;
    guint cookie;
    g_variant_get(reply, "(u)", &cookie);
    g_variant_unref(reply);
    if (GPOINTER_TO_UINT(data) == idle_generation) idle_cookie = cookie;
    else idle_release(bus, cookie);
}

static void idle_fallback(bool on) {
    GdkDisplay *display = gtk_widget_get_display(ui.window);
    if (GDK_IS_X11_DISPLAY(display)) {
        // Bare X servers may not have a session bus or a desktop environment.
        static void *xss;
        if (!xss) xss = dlopen("libXss.so.1", RTLD_LAZY | RTLD_LOCAL);
        if (xss) {
            void (*suspend)(Display *, Bool) = dlsym(xss, "XScreenSaverSuspend");
            if (suspend) suspend(gdk_x11_display_get_xdisplay(display), on);
        }
    }
    ++idle_generation;
    if (on) {
        idle_bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, NULL);
        if (!idle_bus) return;
        g_dbus_connection_call(idle_bus, RW_SAVER, "/org/freedesktop/ScreenSaver", RW_SAVER, "Inhibit",
            g_variant_new("(ss)", "ReWiind", "Playing a game"), G_VARIANT_TYPE("(u)"),
            G_DBUS_CALL_FLAGS_NONE, -1, NULL, idle_reply, GUINT_TO_POINTER(idle_generation));
    } else {
        if (idle_cookie) idle_release(idle_bus, idle_cookie);
        idle_cookie = 0;
        g_clear_object(&idle_bus);
    }
}

void rewiind_desktop_keep_awake(bool on) {
    if (ui.playing == on) return;
    ui.playing = on;
    if (ui.idle_manager) {
        if (on) {
            struct wl_surface *parent = gdk_wayland_window_get_wl_surface(gtk_widget_get_window(ui.window));
            ui.inhibitor = wl_proxy_marshal_flags(ui.idle_manager, 1, &idle_token, 1, 0, NULL, parent);
        } else {
            idle_drop(ui.inhibitor);
            ui.inhibitor = NULL;
        }
    } else idle_fallback(on);
}

void rewiind_desktop_drop_menu(uint64_t handle) {
    if ((uintptr_t)ui.view != handle) return;
    rewiind_desktop_keep_awake(false);
    idle_drop(ui.idle_manager);
    rw_status_close(ui.status);
    if (ui.menu) gtk_widget_destroy(ui.menu);
    if (ui.surface) wl_subsurface_destroy(ui.surface);
    if (ui.child) wl_surface_destroy(ui.child);
    gtk_widget_destroy(ui.window);
    memset(&ui, 0, sizeof ui);
}

// Leave menu navigation to GTK. Send key codes in the same format as SDL's gamepad queue.
static gboolean keyboard(GtkWidget *widget, GdkEventKey *key, gpointer data) {
    guint symbol = 0;
    gdk_keymap_translate_keyboard_state(gdk_keymap_get_for_display(gtk_widget_get_display(widget)),
        key->hardware_keycode, 0, key->group, &symbol, NULL, NULL, NULL);
    if (symbol == GDK_KEY_F10) {
        if (key->type == GDK_KEY_PRESS)
            gtk_menu_popup_at_widget(GTK_MENU(ui.menu), ui.window, GDK_GRAVITY_NORTH_EAST,
                                     GDK_GRAVITY_NORTH_EAST, (GdkEvent *)key);
        return TRUE;
    }
    SDL_Scancode code;
    switch (symbol) {
        case GDK_KEY_Shift_L: code = SDL_SCANCODE_LSHIFT; break;
        case GDK_KEY_Shift_R: code = SDL_SCANCODE_RSHIFT; break;
        case GDK_KEY_KP_Divide: code = SDL_SCANCODE_KP_DIVIDE; break;
        case GDK_KEY_KP_Multiply: code = SDL_SCANCODE_KP_MULTIPLY; break;
        case GDK_KEY_KP_Subtract: code = SDL_SCANCODE_KP_MINUS; break;
        case GDK_KEY_KP_Add: code = SDL_SCANCODE_KP_PLUS; break;
        case GDK_KEY_KP_Insert: case GDK_KEY_KP_0: code = SDL_SCANCODE_KP_0; break;
        case GDK_KEY_KP_End: case GDK_KEY_KP_1: code = SDL_SCANCODE_KP_1; break;
        case GDK_KEY_KP_Down: case GDK_KEY_KP_2: code = SDL_SCANCODE_KP_2; break;
        case GDK_KEY_KP_Page_Down: case GDK_KEY_KP_3: code = SDL_SCANCODE_KP_3; break;
        case GDK_KEY_KP_Left: case GDK_KEY_KP_4: code = SDL_SCANCODE_KP_4; break;
        case GDK_KEY_KP_Begin: case GDK_KEY_KP_5: code = SDL_SCANCODE_KP_5; break;
        case GDK_KEY_KP_Right: case GDK_KEY_KP_6: code = SDL_SCANCODE_KP_6; break;
        case GDK_KEY_KP_Home: case GDK_KEY_KP_7: code = SDL_SCANCODE_KP_7; break;
        case GDK_KEY_KP_Up: case GDK_KEY_KP_8: code = SDL_SCANCODE_KP_8; break;
        case GDK_KEY_KP_Page_Up: case GDK_KEY_KP_9: code = SDL_SCANCODE_KP_9; break;
        case GDK_KEY_KP_Delete: case GDK_KEY_KP_Decimal: code = SDL_SCANCODE_KP_PERIOD; break;
        case GDK_KEY_KP_Enter: code = SDL_SCANCODE_KP_ENTER; break;
        case GDK_KEY_Page_Up: code = SDL_SCANCODE_PAGEUP; break;
        case GDK_KEY_Page_Down: code = SDL_SCANCODE_PAGEDOWN; break;
        default: {
            gunichar c = gdk_keyval_to_unicode(symbol);
            const char *name = gdk_keyval_name(symbol);
            if (c) code = SDL_GetScancodeFromKey(c, NULL);
            else if (name) code = SDL_GetScancodeFromName(name);
            else return FALSE;
        }
    }
    if (code <= SDL_SCANCODE_UNKNOWN || code >= SDL_SCANCODE_COUNT) return FALSE;
    bool down = key->type == GDK_KEY_PRESS;
    SDL_Event event = {.key = {.type = down ? SDL_EVENT_KEY_DOWN : SDL_EVENT_KEY_UP,
        .scancode = code, .down = down, .repeat = down && ui.held[code]}};
    ui.held[code] = down;
    SDL_PushEvent(&event);
    return TRUE;
}

static gboolean focus(GtkWidget *widget, GdkEventFocus *event, gpointer data) {
    if (!event->in) release_keys();
    SDL_Event seen = {.type = event->in ? SDL_EVENT_WINDOW_FOCUS_GAINED : SDL_EVENT_WINDOW_FOCUS_LOST};
    SDL_PushEvent(&seen);
    return FALSE;
}

bool rewiind_desktop_start_video(uint32_t flags) {
    if (!gdk_display_get_default()) {
        g_set_prgname("io.github.younters.ReWiind");
        g_set_application_name("ReWiind");
        gdk_set_program_class("ReWiind");
        const char *driver = SDL_GetHint(SDL_HINT_VIDEO_DRIVER);
        if (driver && (!strcmp(driver, "x11") || !strcmp(driver, "wayland"))) gdk_set_allowed_backends(driver);
        if (!gtk_init_check(NULL, NULL)) return SDL_SetError("GTK could not open the display");
    }
    // A second video backend would register another Wayland data device
    // on the same seat and intercept GTK's drops.
    return SDL_InitSubSystem(flags);
}

int rewiind_desktop_system_theme(void) {
    gboolean dark = FALSE;
    char *theme = NULL;
    g_object_get(gtk_settings_get_default(), "gtk-application-prefer-dark-theme", &dark, "gtk-theme-name", &theme, NULL);
    if (theme && (strstr(theme, "dark") || strstr(theme, "Dark"))) dark = TRUE;
    g_free(theme);
    return dark ? 2 : 1;
}

// Vulkan needs a separate surface so it cannot draw over the title bar.
static void find_compositor(void *data, struct wl_registry *registry, uint32_t name, const char *interface, uint32_t version) {
    if (!strcmp(interface, wl_subcompositor_interface.name))
        *(struct wl_subcompositor **)data = wl_registry_bind(registry, name, &wl_subcompositor_interface, 1);
    else if (!strcmp(interface, idle_manager.name) && !ui.idle_manager)
        ui.idle_manager = wl_registry_bind(registry, name, &idle_manager, 1);
}

static void removed(void *data, struct wl_registry *registry, uint32_t name) {}

static void move_surface(GtkWidget *view, GtkAllocation *allocation, gpointer data) {
    int x, y;
    if (!ui.surface || !gtk_widget_translate_coordinates(view, ui.window, 0, 0, &x, &y)) return;
    wl_subsurface_set_position(ui.surface, x, y);
    wl_surface_set_buffer_scale(ui.child, gtk_widget_get_scale_factor(view));
    gtk_widget_queue_draw(ui.window);
}

// A Wayland click normally gives the subsurface keyboard focus as well.
// Route pointer events through the drawing area so GTK retains its menu
// accelerators and consumes menu navigation before it reaches the game.
static gboolean pointer(GtkWidget *view, GdkEvent *event, gpointer data) {
    SDL_Event seen = {0};
    switch (event->type) {
        case GDK_ENTER_NOTIFY:
            seen.type = SDL_EVENT_MOUSE_MOTION;
            seen.motion.x = event->crossing.x;
            seen.motion.y = event->crossing.y;
            break;
        case GDK_MOTION_NOTIFY:
            seen.type = SDL_EVENT_MOUSE_MOTION;
            seen.motion.x = event->motion.x;
            seen.motion.y = event->motion.y;
            break;
        case GDK_BUTTON_PRESS:
        case GDK_BUTTON_RELEASE:
            seen.type = event->type == GDK_BUTTON_PRESS ? SDL_EVENT_MOUSE_BUTTON_DOWN : SDL_EVENT_MOUSE_BUTTON_UP;
            seen.button.button = event->button.button;
            seen.button.down = event->type == GDK_BUTTON_PRESS;
            seen.button.x = event->button.x;
            seen.button.y = event->button.y;
            break;
        case GDK_SCROLL: {
            GdkEventScroll scroll = event->scroll;
            seen.type = SDL_EVENT_MOUSE_WHEEL;
            seen.wheel.x = scroll.direction == GDK_SCROLL_SMOOTH ? scroll.delta_x :
                (scroll.direction == GDK_SCROLL_RIGHT) - (scroll.direction == GDK_SCROLL_LEFT);
            seen.wheel.y = scroll.direction == GDK_SCROLL_SMOOTH ? -scroll.delta_y :
                (scroll.direction == GDK_SCROLL_UP) - (scroll.direction == GDK_SCROLL_DOWN);
            break;
        }
        case GDK_LEAVE_NOTIFY: seen.type = SDL_EVENT_WINDOW_MOUSE_LEAVE; break;
        default: return FALSE;
    }
    SDL_PushEvent(&seen);
    return TRUE;
}

static bool attach_surface(void) {
    struct wl_display *display = gdk_wayland_display_get_wl_display(gdk_display_get_default());
    struct wl_subcompositor *compositor = NULL;
    struct wl_registry *registry = wl_display_get_registry(display);
    static const struct wl_registry_listener listener = {find_compositor, removed};
    wl_registry_add_listener(registry, &listener, &compositor);
    wl_display_roundtrip(display);
    wl_registry_destroy(registry);
    if (!compositor) return SDL_SetError("This Wayland compositor does not support subsurfaces");
    struct wl_surface *parent = gdk_wayland_window_get_wl_surface(gtk_widget_get_window(ui.window));
    struct wl_compositor *owner = gdk_wayland_display_get_wl_compositor(gdk_display_get_default());
    ui.child = wl_compositor_create_surface(owner);
    if (ui.child) ui.surface = wl_subcompositor_get_subsurface(compositor, ui.child, parent);
    wl_subcompositor_destroy(compositor);
    if (!ui.surface) return SDL_SetError("Cannot attach the drawing area");
    wl_subsurface_set_desync(ui.surface);
    struct wl_region *empty = wl_compositor_create_region(owner);
    wl_surface_set_input_region(ui.child, empty);
    wl_region_destroy(empty);
    g_signal_connect(ui.view, "size-allocate", G_CALLBACK(move_surface), NULL);
    GtkAllocation allocation;
    gtk_widget_get_allocation(ui.view, &allocation);
    move_surface(ui.view, &allocation, NULL);
    return true;
}

uint64_t rewiind_desktop_window(const char *title, int width, int height, bool active) {
    ui.window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    install_menu();
    gtk_window_set_title(GTK_WINDOW(ui.window), title);
    gtk_window_set_focus_on_map(GTK_WINDOW(ui.window), active);
    ui.view = gtk_drawing_area_new();
    gtk_widget_set_app_paintable(ui.view, TRUE);
    gtk_container_add(GTK_CONTAINER(ui.window), ui.view);
    gtk_widget_add_events(ui.view, GDK_POINTER_MOTION_MASK | GDK_BUTTON_PRESS_MASK | GDK_BUTTON_RELEASE_MASK |
        GDK_SCROLL_MASK | GDK_SMOOTH_SCROLL_MASK | GDK_ENTER_NOTIFY_MASK | GDK_LEAVE_NOTIFY_MASK);
    g_signal_connect(ui.view, "event", G_CALLBACK(pointer), NULL);
    gtk_widget_show(ui.view);
    ui.flags = UINT32_MAX;
    rewiind_desktop_file_menu((uintptr_t)ui.view, 0);
    gtk_window_set_default_size(GTK_WINDOW(ui.window), width, height);
    g_signal_connect(ui.window, "delete-event", G_CALLBACK(close_window), NULL);
    g_signal_connect(ui.window, "key-press-event", G_CALLBACK(keyboard), NULL);
    g_signal_connect(ui.window, "key-release-event", G_CALLBACK(keyboard), NULL);
    g_signal_connect(ui.window, "focus-in-event", G_CALLBACK(focus), NULL);
    g_signal_connect(ui.window, "focus-out-event", G_CALLBACK(focus), NULL);
    gtk_widget_show(ui.window);
    pump();
    GdkWindow *view = gtk_widget_get_window(ui.view);
    if (GDK_IS_WAYLAND_DISPLAY(gdk_display_get_default())) {
        if (attach_surface()) return (uintptr_t)ui.view;
    } else if (GDK_IS_X11_WINDOW(view) && gdk_window_ensure_native(view)) {
        return (uintptr_t)ui.view;
    } else {
        SDL_SetError("Cannot give Vulkan its own drawing area");
    }
    rewiind_desktop_drop_menu((uintptr_t)ui.view);
    return 0;
}

int rewiind_desktop_surface(uint64_t handle, uint64_t *display, uint64_t *window) {
    if ((uintptr_t)ui.view != handle) return 0;
    GdkDisplay *connection = gtk_widget_get_display(ui.view);
    if (ui.child) {
        *display = (uintptr_t)gdk_wayland_display_get_wl_display(connection);
        *window = (uintptr_t)ui.child;
        return 2;
    }
    *display = (uintptr_t)gdk_x11_display_get_xdisplay(connection);
    *window = gdk_x11_window_get_xid(gtk_widget_get_window(ui.view));
    return 1;
}

// File choosers and drops use the same drawing area as the library.
GtkWidget *rewiind_desktop_view(void) { return ui.view; }

void rewiind_desktop_cursor(bool visible) {
    if (!ui.view || ui.hidden_cursor == !visible) return;
    ui.hidden_cursor = !visible;
    GdkCursor *cursor = visible ? NULL : gdk_cursor_new_for_display(gtk_widget_get_display(ui.view), GDK_BLANK_CURSOR);
    gdk_window_set_cursor(gtk_widget_get_window(ui.view), cursor);
    if (cursor) g_object_unref(cursor);
}

void rewiind_desktop_rename(uint64_t handle, const char *title) {
    gtk_window_set_title(GTK_WINDOW(ui.window), title);
}

void rewiind_desktop_version(const char *version) {
    g_strlcpy(ui.version, version, sizeof ui.version);
}

void rewiind_desktop_hide(uint64_t handle) {
    rw_status_close(ui.status);
    ui.status = NULL;
    gtk_widget_hide(ui.window);
}

void rewiind_desktop_restore(uint64_t handle, bool move, int x, int y, bool maximize, bool fullscreen) {
    if (move && GDK_IS_X11_DISPLAY(gdk_display_get_default())) gtk_window_move(GTK_WINDOW(ui.window), x, y);
    if (maximize) gtk_window_maximize(GTK_WINDOW(ui.window));
    if (fullscreen) gtk_window_fullscreen(GTK_WINDOW(ui.window));
}

uint64_t rewiind_desktop_frame(uint64_t handle, int *x, int *y, int *width, int *height, int *scale) {
    GdkWindow *w = gtk_widget_get_window(ui.window);
    GdkWindowState state = gdk_window_get_state(w);
    *scale = gtk_widget_get_scale_factor(ui.view);
    *width = gtk_widget_get_allocated_width(ui.view) * *scale;
    *height = gtk_widget_get_allocated_height(ui.view) * *scale;
    if (GDK_IS_X11_WINDOW(w)) gtk_window_get_position(GTK_WINDOW(ui.window), x, y);
    return (state & GDK_WINDOW_STATE_FULLSCREEN ? SDL_WINDOW_FULLSCREEN : 0)
        | (state & GDK_WINDOW_STATE_MAXIMIZED ? SDL_WINDOW_MAXIMIZED : 0)
        | (state & GDK_WINDOW_STATE_ICONIFIED ? SDL_WINDOW_MINIMIZED : 0)
        | (gtk_widget_get_mapped(ui.window) && !(state & GDK_WINDOW_STATE_WITHDRAWN) ? 0 : SDL_WINDOW_HIDDEN);
}

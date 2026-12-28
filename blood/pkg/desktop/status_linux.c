// Export the GTK menu over StatusNotifierItem and DBusMenu, including on
// Wayland. There is no dependency on a particular desktop or indicator library.
#include "status_linux.h"
#include <gdk/gdkx.h>
#include <string.h>

#define WATCHER "org.kde.StatusNotifierWatcher"
#define MENU "com.canonical.dbusmenu"
#define ITEM_PATH "/StatusNotifierItem"
#define MENU_PATH "/Menu"

static const char interfaces[] = {
#embed "status_linux.xml" suffix(,)
    0
};

struct RWStatus {
    GtkWidget *menu;
    GList *rows; // GTK keeps the same children and updates their labels and states.
    GDBusConnection *bus;
    guint item, exported, watch, revision;
    GVariant *icons;
    GtkStatusIcon *legacy;
};

static GVariant *pixmaps(GdkPixbuf *image) {
    GVariantBuilder icons;
    g_variant_builder_init(&icons, G_VARIANT_TYPE("a(iiay)"));
    const int sizes[] = {16, 22, 24, 32, 48, 64};
    for (size_t i = 0; i < G_N_ELEMENTS(sizes); ++i) {
        int n = sizes[i];
        g_autoptr(GdkPixbuf) scaled = gdk_pixbuf_scale_simple(image, n, n, GDK_INTERP_HYPER);
        if (!scaled) continue;
        int stride = gdk_pixbuf_get_rowstride(scaled), channels = gdk_pixbuf_get_n_channels(scaled);
        const guchar *src = gdk_pixbuf_read_pixels(scaled);
        g_autofree guchar *bytes = g_malloc(4 * n * n);
        for (int y = 0; y < n; ++y) for (int x = 0; x < n; ++x) {
            const guchar *p = src + y * stride + x * channels;
            guchar *out = bytes + 4 * (y * n + x);
            // Network-order ARGB, independent of the CPU's byte order.
            out[0] = channels == 4 ? p[3] : 255;
            memcpy(out + 1, p, 3);
        }
        g_variant_builder_add(&icons, "(ii@ay)", n, n,
            g_variant_new_fixed_array(G_VARIANT_TYPE_BYTE, bytes, 4 * n * n, 1));
    }
    return g_variant_ref_sink(g_variant_builder_end(&icons));
}

static GVariant *property(GDBusConnection *bus, const char *sender, const char *path, const char *interface,
                          const char *key, GError **error, gpointer data) {
    RWStatus *s = data;
    if (!strcmp(interface, MENU)) {
        if (!strcmp(key, "Version")) return g_variant_new_uint32(3);
        if (!strcmp(key, "IconThemePath")) return g_variant_new_strv(NULL, 0);
        if (!strcmp(key, "TextDirection")) return g_variant_new_string("ltr");
        return g_variant_new_string("normal");
    }
    if (!strcmp(key, "Category")) return g_variant_new_string("ApplicationStatus");
    if (!strcmp(key, "Status")) return g_variant_new_string("Active");
    if (!strcmp(key, "WindowId")) return g_variant_new_uint32(0);
    if (!strcmp(key, "IconName")) return g_variant_new_string("");
    if (!strcmp(key, "IconPixmap")) return g_variant_ref(s->icons);
    if (!strcmp(key, "ToolTip")) return g_variant_new("(sa(iiay)ss)", "", NULL, "ReWiind", "");
    if (!strcmp(key, "ItemIsMenu")) return g_variant_new_boolean(TRUE);
    if (!strcmp(key, "Menu")) return g_variant_new_object_path(MENU_PATH);
    return g_variant_new_string("ReWiind");
}

static GtkWidget *row_at(RWStatus *s, gint id) {
    return id > 0 ? g_list_nth_data(s->rows, id - 1) : NULL;
}

static GVariant *properties(RWStatus *s, gint id) {
    GVariantBuilder b;
    g_variant_builder_init(&b, G_VARIANT_TYPE_VARDICT);
    GtkWidget *row = row_at(s, id);
    if (id == 0) {
        g_variant_builder_add(&b, "{sv}", "children-display", g_variant_new_string("submenu"));
    } else if (row) {
        g_variant_builder_add(&b, "{sv}", "visible", g_variant_new_boolean(gtk_widget_get_visible(row)));
        g_variant_builder_add(&b, "{sv}", "enabled", g_variant_new_boolean(gtk_widget_get_sensitive(row)));
        if (GTK_IS_SEPARATOR_MENU_ITEM(row)) {
            g_variant_builder_add(&b, "{sv}", "type", g_variant_new_string("separator"));
        } else {
            const char *label = gtk_menu_item_get_label(GTK_MENU_ITEM(row));
            g_variant_builder_add(&b, "{sv}", "label", g_variant_new_string(label ? label : ""));
            if (GTK_IS_CHECK_MENU_ITEM(row)) {
                g_variant_builder_add(&b, "{sv}", "toggle-type", g_variant_new_string("radio"));
                g_variant_builder_add(&b, "{sv}", "toggle-state",
                    g_variant_new_int32(gtk_check_menu_item_get_active(GTK_CHECK_MENU_ITEM(row))));
            }
        }
    }
    return g_variant_builder_end(&b);
}

static GVariant *layout(RWStatus *s, gint id, gint depth) {
    GVariantBuilder children;
    g_variant_builder_init(&children, G_VARIANT_TYPE("av"));
    if (!id && depth) {
        gint index = 1;
        for (GList *row = s->rows; row; row = row->next, ++index)
            if (gtk_widget_get_visible(row->data))
                g_variant_builder_add(&children, "v", layout(s, index, 0));
    }
    return g_variant_new("(i@a{sv}av)", id, properties(s, id), &children);
}

static void activate(RWStatus *s, GVariant *event) {
    gint id;
    const char *key;
    g_variant_get_child(event, 0, "i", &id);
    g_variant_get_child(event, 1, "&s", &key);
    GtkWidget *row = row_at(s, id);
    if (!strcmp(key, "clicked") && row && !GTK_IS_SEPARATOR_MENU_ITEM(row)
        && gtk_widget_get_visible(row) && gtk_widget_get_sensitive(row))
        gtk_menu_item_activate(GTK_MENU_ITEM(row));
}

static void invoke(GDBusConnection *bus, const char *sender, const char *path, const char *interface,
                   const char *method, GVariant *args, GDBusMethodInvocation *call, gpointer data) {
    RWStatus *s = data;
    GVariant *reply = NULL;
    if (strcmp(interface, MENU)) {
        if (strcmp(method, "Scroll")) {
            GtkWidget *window = gtk_menu_get_attach_widget(GTK_MENU(s->menu));
            if (window) {
                gtk_window_present(GTK_WINDOW(window));
                gtk_menu_popup_at_widget(GTK_MENU(s->menu), window, GDK_GRAVITY_NORTH_EAST,
                                         GDK_GRAVITY_NORTH_EAST, NULL);
            }
        }
    } else if (!strcmp(method, "GetLayout")) {
        gint id, depth;
        g_variant_get_child(args, 0, "i", &id);
        g_variant_get_child(args, 1, "i", &depth);
        reply = g_variant_new("(u@(ia{sv}av))", s->revision, layout(s, id, depth));
    } else if (!strcmp(method, "GetGroupProperties")) {
        g_autoptr(GVariant) ids = g_variant_get_child_value(args, 0);
        GVariantBuilder list;
        g_variant_builder_init(&list, G_VARIANT_TYPE("a(ia{sv})"));
        gsize count = g_variant_n_children(ids);
        for (gsize i = 0; i < (count ? count : g_list_length(s->rows) + 1); ++i) {
            gint id = (gint)i;
            if (count) g_variant_get_child(ids, i, "i", &id);
            if (!id || row_at(s, id)) g_variant_builder_add(&list, "(i@a{sv})", id, properties(s, id));
        }
        reply = g_variant_new("(a(ia{sv}))", &list);
    } else if (!strcmp(method, "GetProperty")) {
        gint id;
        const char *key;
        g_variant_get(args, "(i&s)", &id, &key);
        g_autoptr(GVariant) props = g_variant_ref_sink(properties(s, id));
        g_autoptr(GVariant) value = g_variant_lookup_value(props, key, NULL);
        if (!value) {
            g_dbus_method_invocation_return_error(call, G_DBUS_ERROR, G_DBUS_ERROR_INVALID_ARGS, "No such property");
            return;
        }
        reply = g_variant_new("(v)", value);
    } else if (!strcmp(method, "AboutToShow")) {
        reply = g_variant_new("(b)", FALSE);
    } else if (!strcmp(method, "AboutToShowGroup")) {
        reply = g_variant_new("(aiai)", NULL, NULL);
    } else if (!strcmp(method, "Event")) {
        activate(s, args);
    } else if (!strcmp(method, "EventGroup")) {
        g_autoptr(GVariant) events = g_variant_get_child_value(args, 0);
        for (gsize i = 0; i < g_variant_n_children(events); ++i) {
            g_autoptr(GVariant) item = g_variant_get_child_value(events, i);
            activate(s, item);
        }
        reply = g_variant_new("(ai)", NULL);
    }
    g_dbus_method_invocation_return_value(call, reply);
}

// Older X11 panels embed a GtkStatusIcon. Do not show two when a modern
// watcher is present. Re-register if the panel restarts or is added later.
G_GNUC_BEGIN_IGNORE_DEPRECATIONS
static void appeared(GDBusConnection *bus, const char *name, const char *owner, gpointer data) {
    RWStatus *s = data;
    if (s->legacy) gtk_status_icon_set_visible(s->legacy, FALSE);
    g_dbus_connection_call(bus, owner, "/StatusNotifierWatcher", WATCHER, "RegisterStatusNotifierItem",
        g_variant_new("(s)", ITEM_PATH), NULL, G_DBUS_CALL_FLAGS_NONE, 5000, NULL, NULL, NULL);
}

static void vanished(GDBusConnection *bus, const char *name, gpointer data) {
    RWStatus *s = data;
    if (s->legacy) gtk_status_icon_set_visible(s->legacy, TRUE);
}

static void popup(GtkStatusIcon *icon, guint button, guint time, gpointer menu) {
    gtk_menu_popup(GTK_MENU(menu), NULL, NULL, gtk_status_icon_position_menu, icon, button, time);
}

static void clicked(GtkStatusIcon *icon, gpointer menu) {
    popup(icon, 0, gtk_get_current_event_time(), menu);
}

RWStatus *rw_status_open(GtkWidget *menu, GdkPixbuf *icon) {
    if (!icon) return NULL;
    RWStatus *s = g_new0(RWStatus, 1);
    s->menu = menu;
    s->rows = gtk_container_get_children(GTK_CONTAINER(menu));
    s->icons = pixmaps(icon);
    s->revision = 1;
    if (GDK_IS_X11_DISPLAY(gdk_display_get_default())) {
        s->legacy = gtk_status_icon_new_from_pixbuf(icon);
        gtk_status_icon_set_visible(s->legacy, FALSE);
        gtk_status_icon_set_tooltip_text(s->legacy, "ReWiind");
        g_signal_connect(s->legacy, "activate", G_CALLBACK(clicked), menu);
        g_signal_connect(s->legacy, "popup-menu", G_CALLBACK(popup), menu);
    }
    // A private connection releases the item when a game replaces the library.
    g_autofree char *address = g_dbus_address_get_for_bus_sync(G_BUS_TYPE_SESSION, NULL, NULL);
    if (address) s->bus = g_dbus_connection_new_for_address_sync(address,
        G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT | G_DBUS_CONNECTION_FLAGS_MESSAGE_BUS_CONNECTION,
        NULL, NULL, NULL);
    if (s->bus) {
        g_dbus_connection_set_exit_on_close(s->bus, FALSE);
        g_autoptr(GDBusNodeInfo) node = g_dbus_node_info_new_for_xml(interfaces, NULL);
        static const GDBusInterfaceVTable callbacks = {.method_call = invoke, .get_property = property};
        s->item = g_dbus_connection_register_object(s->bus, ITEM_PATH, node->interfaces[0], &callbacks, s, NULL, NULL);
        s->exported = g_dbus_connection_register_object(s->bus, MENU_PATH, node->interfaces[1], &callbacks, s, NULL, NULL);
        if (s->item && s->exported) s->watch = g_bus_watch_name_on_connection(s->bus, WATCHER,
            G_BUS_NAME_WATCHER_FLAGS_NONE, appeared, vanished, s, NULL);
    }
    if (!s->watch) vanished(NULL, NULL, s);
    return s;
}
G_GNUC_END_IGNORE_DEPRECATIONS

void rw_status_changed(RWStatus *s) {
    if (s && s->exported) g_dbus_connection_emit_signal(s->bus, NULL, MENU_PATH, MENU, "LayoutUpdated",
        g_variant_new("(ui)", ++s->revision, 0), NULL);
}

void rw_status_close(RWStatus *s) {
    if (!s) return;
    if (s->watch) g_bus_unwatch_name(s->watch);
    if (s->item) g_dbus_connection_unregister_object(s->bus, s->item);
    if (s->exported) g_dbus_connection_unregister_object(s->bus, s->exported);
    if (s->bus) {
        // Close Window can be the very event which led here. Send the
        // DBusMenu reply before disconnecting the item from the watcher.
        g_dbus_connection_flush_sync(s->bus, NULL, NULL);
        g_dbus_connection_close(s->bus, NULL, NULL, NULL);
    }
    g_clear_object(&s->bus);
    g_clear_object(&s->legacy);
    g_variant_unref(s->icons);
    g_list_free(s->rows);
    g_free(s);
}

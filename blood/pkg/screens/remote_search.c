// One user-initiated search per window process. The library and a running game
// have separate processes. Only the window writes commands. The worker never
// touches a widget and never makes the drawing thread wait for Bluetooth.
#include <stdint.h>
#if defined(__linux__) && !defined(__wasm__)
#include <errno.h>
#include <gio/gio.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

extern int rewiind_desktop_radio_search(void);
static int direct_search = -1;

#define ADAPTER "org.bluez.Adapter1"
#define DEVICE "org.bluez.Device1"
#define DEVICES 4
#ifndef RW_SEARCH_SECONDS
#define RW_SEARCH_SECONDS 25
#endif

// Also used by remote_search.blood. After Bluetooth connects, the HID driver
// reports when the Remote is actually available as a controller.
enum { IDLE, SEARCH, PAIR, CONNECT, READY, TIMEOUT, NO_SERVICE, NO_ADAPTER, OFF,
       DENIED, DISCOVERY_FAILED, PAIR_FAILED, CONNECT_FAILED, GONE };
typedef struct {
    GCancellable *cancel;
    GDBusConnection *bus;
    char *adapter;
    uint32_t radio;  // zero for automatic, otherwise hci index + 1
} Search;

static GMutex lock;
static GCond wake;
static Search *active;
static uint32_t phase, chosen, rows[DEVICES];

static void publish(Search *s, uint32_t state) {
    g_mutex_lock(&lock);
    if (active == s) {
        phase = state;
        memset(rows, 0, sizeof rows);
    }
    g_mutex_unlock(&lock);
}

static GVariant *call(Search *s, const char *path, const char *interface, const char *method,
                      const char *type, int timeout, GCancellable *cancel, GError **error) {
    return g_dbus_connection_call_sync(s->bus, "org.bluez", path, interface, method, NULL,
        G_VARIANT_TYPE(type), G_DBUS_CALL_FLAGS_NONE, timeout, cancel, error);
}

static gboolean denied(const GError *error) {
    if (!error) return FALSE;
    g_autofree char *name = g_dbus_error_get_remote_error(error);
    return g_error_matches(error, G_DBUS_ERROR, G_DBUS_ERROR_ACCESS_DENIED)
        || g_strcmp0(name, "org.bluez.Error.NotAuthorized") == 0
        || g_strcmp0(name, "org.bluez.Error.NotPermitted") == 0;
}

static GVariant *objects(Search *s) {
    g_autoptr(GError) error = NULL;
    g_autoptr(GVariant) result = call(s, "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects",
                                     "(a{oa{sa{sv}}})", 4000, s->cancel, &error);
    if (!result) {
        publish(s, denied(error) ? DENIED : NO_SERVICE);
        return NULL;
    }
    return g_variant_get_child_value(result, 0);
}

static gboolean flag(GVariant *dict, const char *name) {
    gboolean value = FALSE;
    g_variant_lookup(dict, name, "b", &value);
    return value;
}

static gboolean start_discovery(Search *s) {
    g_autoptr(GVariant) all = objects(s);
    if (!all) return FALSE;
    gboolean found = FALSE;
    if (s->radio == UINT32_MAX) { publish(s, NO_ADAPTER); return FALSE; }
    g_autofree char *selected = s->radio ? g_strdup_printf("/org/bluez/hci%u", s->radio - 1) : NULL;
    for (gsize i = 0; i < g_variant_n_children(all); ++i) {
        const char *path;
        g_autoptr(GVariant) interfaces = NULL;
        g_variant_get_child(all, i, "{&o@a{sa{sv}}}", &path, &interfaces);
        g_autoptr(GVariant) adapter = g_variant_lookup_value(interfaces, ADAPTER, G_VARIANT_TYPE_VARDICT);
        if (!adapter || (selected && strcmp(path, selected))) continue;
        found = TRUE;
        if (flag(adapter, "Powered")) {
            s->adapter = g_strdup(path);
            break;
        }
    }
    if (!s->adapter) {
        publish(s, found ? OFF : NO_ADAPTER);
        return FALSE;
    }
    g_autoptr(GError) error = NULL;
    g_autoptr(GVariant) started = call(s, s->adapter, ADAPTER, "StartDiscovery", "()", 5000, s->cancel, &error);
    if (!started) publish(s, denied(error) ? DENIED : DISCOVERY_FAILED);
    return started != NULL;
}

// Only Nintendo's two Remote names are eligible. Never take a user-edited Alias,
// send an address to the UI, or pair whichever device happened to respond first.
typedef struct { const char *path; uint32_t id; gboolean paired, nearby; } Candidate;

static Candidate remote(GVariant *device, const char *path, const char *adapter) {
    const char *name, *address, *owner;
    if (!g_variant_lookup(device, "Adapter", "&o", &owner) || strcmp(owner, adapter)
        || !g_variant_lookup(device, "Name", "&s", &name)
        || !g_variant_lookup(device, "Address", "&s", &address) || strlen(address) != 17
        || flag(device, "Connected")) return (Candidate){0};
    gboolean plus = !strcmp(name, "Nintendo RVL-CNT-01-TR");
    if (!plus && strcmp(name, "Nintendo RVL-CNT-01")) return (Candidate){0};
    unsigned a, b;
    if (sscanf(address + 12, "%2x:%2x", &a, &b) != 2) return (Candidate){0};
    gboolean paired = flag(device, "Paired");
    gint16 signal;
    gboolean nearby = g_variant_lookup(device, "RSSI", "n", &signal);
    uint32_t id = 0x10000 | (a << 8) | b | (plus ? 0x20000 : 0) | (paired ? 0x40000 : 0);
    return (Candidate){path, id, paired, nearby};
}

static char *select_remote(Search *s, gboolean *paired) {
    gint64 until = g_get_monotonic_time() + RW_SEARCH_SECONDS * G_TIME_SPAN_SECOND;
    while (!g_cancellable_is_cancelled(s->cancel)) {
        g_autoptr(GVariant) all = objects(s);
        if (!all) return NULL;
        Candidate list[DEVICES] = {0};
        gsize n = 0;
        g_autoptr(GVariant) adapter = g_variant_lookup_value(all, s->adapter, G_VARIANT_TYPE("a{sa{sv}}"));
        g_autoptr(GVariant) props = adapter ? g_variant_lookup_value(adapter, ADAPTER, G_VARIANT_TYPE_VARDICT) : NULL;
        if (!props || !flag(props, "Powered")) {
            publish(s, props ? OFF : NO_ADAPTER);
            return NULL;
        }
        for (gsize i = 0; i < g_variant_n_children(all); ++i) {
            const char *path;
            g_autoptr(GVariant) interfaces = NULL;
            g_variant_get_child(all, i, "{&o@a{sa{sv}}}", &path, &interfaces);
            g_autoptr(GVariant) device = g_variant_lookup_value(interfaces, DEVICE, G_VARIANT_TYPE_VARDICT);
            if (!device) continue;
            Candidate item = remote(device, path, s->adapter);
            if (!item.id) continue;
            // Prefer fresh responses to cached entries from earlier connections.
            gsize at = n;
            while (at && item.nearby && !list[at - 1].nearby) {
                if (at < DEVICES) list[at] = list[at - 1];
                --at;
            }
            if (at < DEVICES) {
                list[at] = item;
                if (n < DEVICES) ++n;
            }
        }
        g_mutex_lock(&lock);
        if (active != s) {
            g_mutex_unlock(&lock);
            return NULL;
        }
        for (gsize i = 0; i < DEVICES; ++i) rows[i] = list[i].id;
        if (!chosen) g_cond_wait_until(&wake, &lock, MIN(until, g_get_monotonic_time() + 400000));
        uint32_t choice = active == s ? chosen : 0;
        g_mutex_unlock(&lock);
        if (choice) {
            // Reject ambiguous suffixes and stale UI events.
            const char *selected = NULL;
            for (gsize i = 0; i < n; ++i) if (list[i].id == choice) {
                if (selected) { publish(s, GONE); return NULL; }
                selected = list[i].path;
                *paired = list[i].paired;
            }
            if (!selected) publish(s, GONE);
            return g_strdup(selected);
        }
        if (g_get_monotonic_time() >= until) {
            publish(s, TIMEOUT);
            return NULL;
        }
    }
    return NULL;
}

static void connect_remote(Search *s, const char *path, gboolean paired) {
    if (!paired) {
        publish(s, PAIR);
        // Use BlueZ's system agent. No custom PIN, automatic trust or removal of existing bonds.
        g_autoptr(GError) error = NULL;
        g_autoptr(GVariant) reply = call(s, path, DEVICE, "Pair", "()", 30000, s->cancel, &error);
        if (!reply) {
            if (g_cancellable_is_cancelled(s->cancel) || g_error_matches(error, G_IO_ERROR, G_IO_ERROR_TIMED_OUT)) {
                g_autoptr(GVariant) stopped = call(s, path, DEVICE, "CancelPairing", "()", 1500, NULL, NULL);
            }
            publish(s, denied(error) ? DENIED : PAIR_FAILED);
            return;
        }
    }
    if (g_cancellable_is_cancelled(s->cancel)) return;
    publish(s, CONNECT);
    g_autoptr(GError) error = NULL;
    g_autoptr(GVariant) reply = call(s, path, DEVICE, "Connect", "()", 15000, s->cancel, &error);
    g_autofree char *name = error ? g_dbus_error_get_remote_error(error) : NULL;
    if (reply || !g_strcmp0(name, "org.bluez.Error.AlreadyConnected")) publish(s, READY);
    else publish(s, denied(error) ? DENIED : CONNECT_FAILED);
}

static gpointer run_search(gpointer data) {
    Search *s = data;
    g_autofree char *address = g_dbus_address_get_for_bus_sync(G_BUS_TYPE_SYSTEM, s->cancel, NULL);
    // Each search owns its connection, so stopping never ends another client's scan.
    if (address) s->bus = g_dbus_connection_new_for_address_sync(address,
        G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT | G_DBUS_CONNECTION_FLAGS_MESSAGE_BUS_CONNECTION,
        NULL, s->cancel, NULL);
    if (!s->bus) {
        publish(s, NO_SERVICE);
    } else {
        g_dbus_connection_set_exit_on_close(s->bus, FALSE);
        if (start_discovery(s)) {
            gboolean paired = FALSE;
            g_autofree char *path = select_remote(s, &paired);
            g_autoptr(GVariant) stopped = call(s, s->adapter, ADAPTER, "StopDiscovery", "()", 2000, NULL, NULL);
            if (path && !g_cancellable_is_cancelled(s->cancel)) connect_remote(s, path, paired);
        }
        g_dbus_connection_close_sync(s->bus, NULL, NULL);
        g_object_unref(s->bus);
    }
    g_mutex_lock(&lock);
    if (active == s) active = NULL;
    g_mutex_unlock(&lock);
    g_object_unref(s->cancel);
    g_free(s->adapter);
    g_free(s);
    return NULL;
}

void rewiind_screens_remote_command(uint32_t command, uint32_t radio) {
    g_mutex_lock(&lock);
    if (getenv("REWIIND_REMOTE_SOCKET")) {
        if (direct_search >= 0) close(direct_search);
        direct_search = command ? rewiind_desktop_radio_search() : -1;
        phase = !command ? IDLE : direct_search < 0 ? NO_SERVICE : SEARCH;
        g_mutex_unlock(&lock);
        return;
    }
    if (command < 2) {
        if (active) g_cancellable_cancel(active->cancel);
        active = NULL;
        chosen = 0;
        memset(rows, 0, sizeof rows);
        phase = IDLE;
        if (command) {
            active = g_new0(Search, 1);
            active->cancel = g_cancellable_new();
            active->radio = radio;
            phase = SEARCH;
            g_thread_unref(g_thread_new("wii-search", run_search, active));
        }
    } else if (active && phase == SEARCH && !chosen) {
        for (int i = 0; i < DEVICES; ++i) if (rows[i] == command) chosen = command;
    }
    g_cond_broadcast(&wake);
    g_mutex_unlock(&lock);
}

uint32_t rewiind_screens_remote_state(uint32_t *out, uint32_t count) {
    g_mutex_lock(&lock);
    if (count == DEVICES) memcpy(out, rows, sizeof rows);
    if (direct_search >= 0) {
        uint8_t step;
        ssize_t n;
        while ((n = recv(direct_search, &step, 1, 0)) == 1) phase = step;
        if (n == 0 || (n < 0 && errno != EAGAIN && errno != EINTR)) {
            close(direct_search);
            direct_search = -1;
            if (phase == SEARCH || phase == CONNECT) phase = CONNECT_FAILED;
        }
    }
    uint32_t state = phase;
    g_mutex_unlock(&lock);
    return state;
}
#elif !defined(__wasm__)
#ifdef _WIN32
#include <windows.h>
#include <shellapi.h>
#elif defined(__APPLE__)
// Requests may come from a different thread or before the Bluetooth driver starts.
// The driver polls this flag and makes IOBluetooth calls on its own thread.
#include <stdbool.h>
#include <stdatomic.h>
static _Atomic bool sync_requested;
bool rewiind_bt_wants_sync(void) { return atomic_load(&sync_requested); }
#endif
void rewiind_screens_remote_command(uint32_t command, uint32_t radio) {
    (void)radio;
#ifdef _WIN32
    if (command == 1) ShellExecuteW(NULL, L"open", L"ms-settings:bluetooth", NULL, NULL, SW_SHOWNORMAL);
#elif defined(__APPLE__)
    atomic_store(&sync_requested, command != 0);
#endif
}
uint32_t rewiind_screens_remote_state(uint32_t *out, uint32_t count) { return 0; }
#endif

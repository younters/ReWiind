// Exercise two successive windows in one process, as the library does when
// you launch a game and come back. The Python test acts as the desktop panel.
#include "file_menu_linux.c"
#include <stdio.h>

int main(void) {
    if (!rewiind_desktop_start_video(SDL_INIT_EVENTS)) return 1;
    for (int i = 0; i < 2; ++i) {
        uint64_t handle = rewiind_desktop_window("ReWiind", 840, 540, true);
        if (!handle || gtk_window_get_titlebar(GTK_WINDOW(ui.window))) return 2;
        rewiind_desktop_file_menu(handle, RW_ADD | RW_HOME_LIBRARY | RW_HAS_DISPLAY);
        // Focus leaves before the first asynchronous inhibit reply.
        rewiind_desktop_keep_awake(true);
        rewiind_desktop_keep_awake(false);
        rewiind_desktop_keep_awake(true);
        rewiind_desktop_keep_awake(true);
        const gint64 until = g_get_monotonic_time() + 20 * G_TIME_SPAN_SECOND;
        bool changed = false;
        for (;;) {
            if (g_get_monotonic_time() > until) return 3;
            uint32_t action = rewiind_desktop_menu_command(handle);
            if (action == RW_CLOSE && changed) break;
            if (action == RW_CONTROLLERS && !changed) {
                rewiind_desktop_keep_awake(false);
                changed = true;
                rewiind_desktop_file_menu(handle, RW_MAIN_WII | RW_HOME_GAME | RW_HAS_DISPLAY | RW_LOCKED);
            } else if (action) {
                fprintf(stderr, "Unexpected menu command %u\n", action);
                return 4;
            }
            g_usleep(1000);
        }
        rewiind_desktop_drop_menu(handle);
    }
    return 0;
}

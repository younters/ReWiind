// The tray and F10 share a single GTK menu. A window owns one status item.
#pragma once
#include <gtk/gtk.h>

typedef struct RWStatus RWStatus;
RWStatus *rw_status_open(GtkWidget *menu, GdkPixbuf *icon);
void rw_status_changed(RWStatus *status);
void rw_status_close(RWStatus *status);

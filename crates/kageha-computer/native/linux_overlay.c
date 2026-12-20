/* kageha-linux-overlay: ~125-LOC native X11 transparent click-through HUD & AR visor host.
 * Build: gcc -O2 linux_overlay.c -o kageha-linux-overlay $(pkg-config --cflags --libs gtk+-3.0 webkit2gtk-4.1 x11)
 * Stdin protocol (tab-delimited, zero JSON parsing in C): SYNC\t<wids_csv>\t<snap_path>\t<state_json>\n
 */
#include <gtk/gtk.h>
#include <gdk/gdkx.h>
#include <webkit2/webkit2.h>
#include <X11/Xlib.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { Window id; int x, y, w, h, vis; } Tracked;
static struct {
    GtkWidget *win; WebKitWebView *web; Display *xdpy;
    Tracked tr[32]; int ntr; guint timer; gboolean loaded;
    char *pend_wids, *pend_snap, *pend_json;
} A = {0};

static int x_ignore(Display *d, XErrorEvent *e) { (void)d; (void)e; return 0; }

static void set_rects(const char *csv) {
    cairo_region_t *reg = cairo_region_create();
    if (csv && *csv) {
        const char *p = csv;
        while (*p) {
            int x, y, w, h;
            if (sscanf(p, "%d,%d,%d,%d", &x, &y, &w, &h) == 4 && w > 0 && h > 0) {
                cairo_rectangle_int_t r = {x, y, w, h};
                cairo_region_union_rectangle(reg, &r);
            }
            p = strchr(p, ';');
            if (!p) break;
            p++;
        }
    }
    gtk_widget_input_shape_combine_region(A.win, reg);
    if (gtk_widget_get_window(A.win)) gdk_window_input_shape_combine_region(gtk_widget_get_window(A.win), reg, 0, 0);
    if (A.web && gtk_widget_get_window(GTK_WIDGET(A.web))) gdk_window_input_shape_combine_region(gtk_widget_get_window(GTK_WIDGET(A.web)), reg, 0, 0);
    gdk_display_flush(gdk_display_get_default());
    cairo_region_destroy(reg);
}

static gboolean on_map(GtkWidget *w, GdkEvent *e, gpointer u) { (void)w; (void)e; (void)u; set_rects(NULL); return FALSE; }

static void on_rects(WebKitUserContentManager *m, WebKitJavascriptResult *res, gpointer u) {
    (void)m; (void)u;
    JSCValue *v = webkit_javascript_result_get_js_value(res);
    if (jsc_value_is_string(v)) { char *s = jsc_value_to_string(v); set_rects(s); g_free(s); }
}

static gboolean poll_windows(gpointer force) {
    if (A.ntr == 0) { A.timer = 0; return FALSE; }
    if (!A.loaded || !A.xdpy) return TRUE;
    XSetErrorHandler(x_ignore);
    Window root = DefaultRootWindow(A.xdpy);
    gboolean changed = (force != NULL);
    for (int i = 0; i < A.ntr; i++) {
        XWindowAttributes at;
        int x = 0, y = 0, w = 0, h = 0, vis = 0;
        if (XGetWindowAttributes(A.xdpy, A.tr[i].id, &at) && at.map_state == IsViewable) {
            Window ch; XTranslateCoordinates(A.xdpy, A.tr[i].id, root, 0, 0, &x, &y, &ch);
            w = at.width; h = at.height; vis = 1;
        }
        if (vis != A.tr[i].vis || x != A.tr[i].x || y != A.tr[i].y || w != A.tr[i].w || h != A.tr[i].h) {
            A.tr[i].x = x; A.tr[i].y = y; A.tr[i].w = w; A.tr[i].h = h; A.tr[i].vis = vis;
            changed = TRUE;
        }
    }
    if (!changed) return TRUE;
    GString *js = g_string_new("window.__kagehaUpdateBounds&&window.__kagehaUpdateBounds({");
    for (int i = 0; i < A.ntr; i++) {
        if (i) g_string_append_c(js, ',');
        if (A.tr[i].vis) g_string_append_printf(js, "\"%lu\":{\"x\":%d,\"y\":%d,\"width\":%d,\"height\":%d,\"visible\":true}", (unsigned long)A.tr[i].id, A.tr[i].x, A.tr[i].y, A.tr[i].w, A.tr[i].h);
        else g_string_append_printf(js, "\"%lu\":{\"visible\":false}", (unsigned long)A.tr[i].id);
    }
    g_string_append(js, "});");
    webkit_web_view_evaluate_javascript(A.web, js->str, -1, NULL, NULL, NULL, NULL, NULL);
    g_string_free(js, TRUE);
    return TRUE;
}

static void on_snap(GObject *src, GAsyncResult *res, gpointer data) {
    char *path = data; GError *err = NULL;
    cairo_surface_t *s = webkit_web_view_get_snapshot_finish(WEBKIT_WEB_VIEW(src), res, &err);
    if (s) { cairo_surface_write_to_png(s, path); cairo_surface_destroy(s); }
    if (err) g_error_free(err);
    puts("{\"ok\":true}"); fflush(stdout); g_free(path);
}

static gboolean take_snap(gpointer p) {
    webkit_web_view_get_snapshot(A.web, WEBKIT_SNAPSHOT_REGION_VISIBLE, WEBKIT_SNAPSHOT_OPTIONS_TRANSPARENT_BACKGROUND, NULL, on_snap, p);
    return FALSE;
}

static void apply(const char *wids, const char *snap, const char *json) {
    A.ntr = 0;
    for (const char *p = wids; p && *p && A.ntr < 32;) {
        char *end = NULL; unsigned long id = strtoul(p, &end, 10);
        if (id) { A.tr[A.ntr++] = (Tracked){(Window)id, 0, 0, 0, 0, -1}; }
        p = (end && *end == ',') ? end + 1 : NULL;
    }
    GString *js = g_string_new("window.__kagehaOverlayApply&&window.__kagehaOverlayApply(");
    g_string_append(js, json); g_string_append(js, ");");
    webkit_web_view_evaluate_javascript(A.web, js->str, -1, NULL, NULL, NULL, NULL, NULL);
    g_string_free(js, TRUE);
    if (A.ntr > 0) { poll_windows((gpointer)1); if (!A.timer) A.timer = g_timeout_add(33, poll_windows, NULL); }
    if (snap && *snap) g_timeout_add(80, take_snap, g_strdup(snap));
    else { puts("{\"ok\":true}"); fflush(stdout); }
}

static void on_load(WebKitWebView *w, WebKitLoadEvent ev, gpointer u) {
    (void)w; (void)u;
    if (ev == WEBKIT_LOAD_FINISHED) {
        A.loaded = TRUE;
        if (A.pend_json) {
            apply(A.pend_wids, A.pend_snap, A.pend_json);
            g_clear_pointer(&A.pend_wids, g_free); g_clear_pointer(&A.pend_snap, g_free); g_clear_pointer(&A.pend_json, g_free);
        }
    }
}

static gboolean on_stdin(GIOChannel *ch, GIOCondition c, gpointer u) {
    (void)u;
    char *line = NULL; gsize n = 0;
    if ((c & (G_IO_HUP | G_IO_ERR)) || g_io_channel_read_line(ch, &line, &n, NULL, NULL) != G_IO_STATUS_NORMAL || !line) {
        gtk_main_quit(); return FALSE;
    }
    while (n && (line[n - 1] == '\n' || line[n - 1] == '\r')) line[--n] = 0;
    char *t1 = strchr(line, '\t'), *t2 = t1 ? strchr(t1 + 1, '\t') : NULL, *t3 = t2 ? strchr(t2 + 1, '\t') : NULL;
    if (t1 && t2 && t3 && strncmp(line, "SYNC\t", 5) == 0) {
        *t2 = 0; *t3 = 0;
        if (A.loaded) apply(t1 + 1, t2 + 1, t3 + 1);
        else {
            g_free(A.pend_wids); g_free(A.pend_snap); g_free(A.pend_json);
            A.pend_wids = g_strdup(t1 + 1); A.pend_snap = g_strdup(t2 + 1); A.pend_json = g_strdup(t3 + 1);
        }
    } else { puts("{\"ok\":false}"); fflush(stdout); }
    g_free(line);
    return TRUE;
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    gtk_init(&argc, &argv);
    GtkWidget *w = A.win = gtk_window_new(GTK_WINDOW_POPUP);
    gtk_window_set_decorated(GTK_WINDOW(w), FALSE);
    gtk_window_set_keep_above(GTK_WINDOW(w), TRUE);
    gtk_window_stick(GTK_WINDOW(w));
    gtk_window_set_accept_focus(GTK_WINDOW(w), FALSE);
    gtk_widget_set_app_paintable(w, TRUE);
    GdkVisual *vis = gdk_screen_get_rgba_visual(gtk_widget_get_screen(w));
    if (vis) gtk_widget_set_visual(w, vis);
    GdkDisplay *d = gdk_display_get_default(); A.xdpy = GDK_DISPLAY_XDISPLAY(d);
    GdkRectangle g = {0, 0, 1440, 900};
    GdkMonitor *m = gdk_display_get_primary_monitor(d); if (!m) m = gdk_display_get_monitor(d, 0);
    if (m) gdk_monitor_get_geometry(m, &g);
    gtk_window_move(GTK_WINDOW(w), g.x, g.y); gtk_window_set_default_size(GTK_WINDOW(w), g.width, g.height);
    gtk_widget_set_size_request(w, g.width, g.height);
    WebKitUserContentManager *ucm = webkit_user_content_manager_new();
    g_signal_connect(ucm, "script-message-received::kagehaRects", G_CALLBACK(on_rects), NULL);
    webkit_user_content_manager_register_script_message_handler(ucm, "kagehaRects");
    A.web = WEBKIT_WEB_VIEW(webkit_web_view_new_with_user_content_manager(ucm));
    GdkRGBA clear = {0, 0, 0, 0}; webkit_web_view_set_background_color(A.web, &clear);
    g_signal_connect(A.web, "load-changed", G_CALLBACK(on_load), NULL);
    gtk_container_add(GTK_CONTAINER(w), GTK_WIDGET(A.web));
    gchar *html = NULL; if (!g_file_get_contents(argv[1], &html, NULL, NULL)) return 1;
    webkit_web_view_load_html(A.web, html, "file:///"); g_free(html);
    g_signal_connect(w, "map-event", G_CALLBACK(on_map), NULL);
    gtk_widget_show_all(w); set_rects(NULL);
    GIOChannel *ch = g_io_channel_unix_new(fileno(stdin));
    g_io_channel_set_encoding(ch, NULL, NULL);
    g_io_add_watch(ch, G_IO_IN | G_IO_HUP | G_IO_ERR, on_stdin, NULL);
    gtk_main();
    return 0;
}

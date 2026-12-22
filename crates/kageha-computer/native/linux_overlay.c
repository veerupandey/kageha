/* kageha-linux-overlay: ~125-LOC native X11 transparent click-through HUD & AR visor host.
 * Build: gcc -O2 linux_overlay.c -o kageha-linux-overlay $(pkg-config --cflags --libs gtk+-3.0 webkit2gtk-4.1 x11)
 * Stdin protocol (tab-delimited, zero JSON parsing in C): SYNC\t<wids_csv>\t<snap_path>\t<state_json>\n
 */
#include <gtk/gtk.h>
#include <gdk/gdkx.h>
#include <gdk/gdkkeysyms.h>
#include <webkit2/webkit2.h>
#include <X11/Xlib.h>
#include <X11/Xatom.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { Window id; int x, y, w, h, vis; } Tracked;
typedef struct { Window id; int x, y, w, h; char app[64], title[128]; } CapWin;
static struct {
    GtkWidget *win, *cwin; WebKitWebView *web; Display *xdpy;
    Tracked tr[32]; int ntr; guint timer; gboolean loaded;
    char *pend_wids, *pend_snap, *pend_json;
    Atom a_stack, a_name;
    CapWin cw[64]; int ncw, cap_hov;
    char *cap_req, *cap_snap; int cap_drag, cap_npts; GdkRectangle cap_geo;
    double cap_px[256], cap_py[256], cap_minx, cap_maxx, cap_miny, cap_maxy;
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

static void json_esc(const char *s, char *out, size_t cap) {
    size_t j = 0;
    for (; s && *s && j + 2 < cap; s++) {
        unsigned char c = (unsigned char)*s;
        if (c == '"' || c == '\\') { out[j++] = '\\'; out[j++] = (char)c; }
        else if (c >= 0x20) out[j++] = (char)c;
    }
    out[j] = 0;
}

static void cache_x11_windows(void) {
    A.ncw = 0; A.cap_hov = -1;
    if (!A.xdpy) return;
    XSetErrorHandler(x_ignore);
    Window root = DefaultRootWindow(A.xdpy);
    Window self_w = A.win && gtk_widget_get_window(A.win) ? GDK_WINDOW_XID(gtk_widget_get_window(A.win)) : 0;
    Window cap_w = A.cwin && gtk_widget_get_window(A.cwin) ? GDK_WINDOW_XID(gtk_widget_get_window(A.cwin)) : 0;
    if (!A.a_stack) A.a_stack = XInternAtom(A.xdpy, "_NET_CLIENT_LIST_STACKING", True);
    if (!A.a_name) A.a_name = XInternAtom(A.xdpy, "_NET_WM_NAME", True);
    Atom type; int fmt; unsigned long n = 0, rem = 0; unsigned char *data = NULL;
    Window *wins = NULL, qr, qp, *qch = NULL; unsigned int qn = 0;
    if (A.a_stack && XGetWindowProperty(A.xdpy, root, A.a_stack, 0, 256, False, XA_WINDOW, &type, &fmt, &n, &rem, &data) == Success && data) wins = (Window *)data;
    else if (XQueryTree(A.xdpy, root, &qr, &qp, &qch, &qn) && qch) { wins = qch; n = qn; }
    GdkWindow *groot = gdk_get_default_root_window();
    int scale = groot ? gdk_window_get_scale_factor(groot) : 1;
    if (scale < 1) scale = 1;
    for (long i = (long)n - 1; i >= 0 && A.ncw < 64; i--) {
        Window w = wins[i], ch; XWindowAttributes at; int wx = 0, wy = 0;
        if (w == self_w || w == cap_w || !XGetWindowAttributes(A.xdpy, w, &at) || at.map_state != IsViewable || at.width < 32 || at.height < 32) continue;
        XTranslateCoordinates(A.xdpy, w, root, 0, 0, &wx, &wy, &ch);
        CapWin *c = &A.cw[A.ncw++]; *c = (CapWin){w, wx / scale, wy / scale, at.width / scale, at.height / scale, {0}, {0}};
        unsigned char *nm = NULL; unsigned long nn = 0;
        if (A.a_name && XGetWindowProperty(A.xdpy, w, A.a_name, 0, 64, False, AnyPropertyType, &type, &fmt, &nn, &rem, &nm) == Success && nm) { json_esc((const char *)nm, c->title, sizeof(c->title)); XFree(nm); }
        XClassHint chint = {0};
        if (XGetClassHint(A.xdpy, w, &chint)) {
            if (chint.res_class) { json_esc(chint.res_class, c->app, sizeof(c->app)); XFree(chint.res_class); }
            if (chint.res_name) XFree(chint.res_name);
        }
    }
    if (data) XFree(data);
    if (qch) XFree(qch);
}

static int hit_win(int px, int py) {
    for (int i = 0; i < A.ncw; i++)
        if (px >= A.cw[i].x && px <= A.cw[i].x + A.cw[i].w && py >= A.cw[i].y && py <= A.cw[i].y + A.cw[i].h) return i;
    return -1;
}

static void add_cap_pt(double x, double y) {
    int idx = (A.cap_npts < 256) ? A.cap_npts++ : 255;
    A.cap_px[idx] = x; A.cap_py[idx] = y;
    if (A.cap_npts == 1) { A.cap_minx = A.cap_maxx = x; A.cap_miny = A.cap_maxy = y; }
    else {
        if (x < A.cap_minx) A.cap_minx = x; else if (x > A.cap_maxx) A.cap_maxx = x;
        if (y < A.cap_miny) A.cap_miny = y; else if (y > A.cap_maxy) A.cap_maxy = y;
    }
}

static void destroy_capture_win(void) {
    if (!A.cwin) return;
    GdkDisplay *d = gdk_display_get_default();
    if (d && gdk_display_get_default_seat(d)) gdk_seat_ungrab(gdk_display_get_default_seat(d));
    gtk_widget_hide(A.cwin); gtk_widget_destroy(A.cwin); A.cwin = NULL;
    if (d) gdk_display_sync(d);
}

static void end_capture(gboolean cancelled, int x, int y, int w, int h, gboolean is_lasso, Window wid, const char *app, const char *title) {
    destroy_capture_win();
    char req_e[128], snap_e[512]; json_esc(A.cap_req ? A.cap_req : "", req_e, sizeof(req_e));
    if (cancelled) {
        printf("{\"ok\":true,\"kind\":\"desktop_point\",\"request_id\":\"%s\",\"cancelled\":true}\n", req_e);
    } else {
        gboolean saved = FALSE; GdkWindow *root = gdk_get_default_root_window();
        if (root) {
            int rw = gdk_window_get_width(root), rh = gdk_window_get_height(root);
            if (x < 0) { w += x; x = 0; } if (y < 0) { h += y; y = 0; }
            if (x + w > rw) w = rw - x; if (y + h > rh) h = rh - y;
        }
        if (root && A.cap_snap && *A.cap_snap && w >= 4 && h >= 4) {
            GdkPixbuf *pb = gdk_pixbuf_get_from_window(root, x, y, w, h);
            if (pb) {
                if (is_lasso && A.cap_npts >= 2) {
                    int pw = gdk_pixbuf_get_width(pb), ph = gdk_pixbuf_get_height(pb);
                    double sx = (double)pw / w, sy = (double)ph / h;
                    cairo_surface_t *surf = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph);
                    cairo_t *cr = cairo_create(surf);
                    gdk_cairo_set_source_pixbuf(cr, pb, 0, 0); cairo_paint(cr);
                    cairo_set_source_rgba(cr, 0.13, 0.83, 0.93, 0.92); cairo_set_line_width(cr, 3.0 * sx);
                    cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND); cairo_set_line_join(cr, CAIRO_LINE_JOIN_ROUND);
                    cairo_move_to(cr, (A.cap_geo.x + A.cap_px[0] - x) * sx, (A.cap_geo.y + A.cap_py[0] - y) * sy);
                    for (int i = 1; i < A.cap_npts; i++) cairo_line_to(cr, (A.cap_geo.x + A.cap_px[i] - x) * sx, (A.cap_geo.y + A.cap_py[i] - y) * sy);
                    cairo_stroke(cr); saved = (cairo_surface_write_to_png(surf, A.cap_snap) == CAIRO_STATUS_SUCCESS);
                    cairo_destroy(cr); cairo_surface_destroy(surf);
                } else saved = gdk_pixbuf_save(pb, A.cap_snap, "png", NULL, NULL);
                g_object_unref(pb);
            }
        }
        json_esc(saved ? A.cap_snap : "", snap_e, sizeof(snap_e));
        printf("{\"ok\":true,\"kind\":\"desktop_point\",\"request_id\":\"%s\",\"cancelled\":false,\"window_id\":%lu,\"app\":\"%s\",\"title\":\"%s\",\"rect\":[%d,%d,%d,%d],\"snapshot_path\":\"%s\"}\n",
               req_e, (unsigned long)wid, (app && *app) ? app : "Desktop", title ? title : "", x, y, w, h, snap_e);
    }
    fflush(stdout); g_clear_pointer(&A.cap_req, g_free); g_clear_pointer(&A.cap_snap, g_free);
    A.cap_drag = A.cap_npts = A.ncw = 0; A.cap_hov = -1;
}

static gboolean on_cap_draw(GtkWidget *w, cairo_t *cr, gpointer u) {
    (void)w; (void)u;
    cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE); cairo_set_source_rgba(cr, 0.01, 0.03, 0.09, 0.14); cairo_paint(cr);
    cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
    if (!A.cap_drag && A.cap_hov >= 0 && A.cap_hov < A.ncw) {
        CapWin *c = &A.cw[A.cap_hov]; double lx = c->x - A.cap_geo.x, ly = c->y - A.cap_geo.y;
        cairo_set_source_rgba(cr, 0.13, 0.83, 0.93, 0.12); cairo_rectangle(cr, lx, ly, c->w, c->h); cairo_fill(cr);
        cairo_set_source_rgba(cr, 0.13, 0.83, 0.93, 0.9); cairo_set_line_width(cr, 2.0); cairo_rectangle(cr, lx, ly, c->w, c->h); cairo_stroke(cr);
    } else if (A.cap_drag && A.cap_npts >= 2) {
        cairo_set_source_rgba(cr, 0.13, 0.83, 0.93, 0.14);
        cairo_rectangle(cr, A.cap_minx, A.cap_miny, A.cap_maxx - A.cap_minx, A.cap_maxy - A.cap_miny); cairo_fill(cr);
        cairo_set_source_rgba(cr, 0.22, 0.91, 0.98, 0.92); cairo_set_line_width(cr, 2.5);
        cairo_move_to(cr, A.cap_px[0], A.cap_py[0]);
        for (int i = 1; i < A.cap_npts; i++) cairo_line_to(cr, A.cap_px[i], A.cap_py[i]);
        cairo_stroke(cr);
    }
    return TRUE;
}

static gboolean on_cap_key(GtkWidget *w, GdkEventKey *e, gpointer u) {
    (void)w; (void)u; if (e->keyval == GDK_KEY_Escape) { end_capture(TRUE, 0, 0, 0, 0, FALSE, 0, "", ""); return TRUE; } return FALSE;
}

static gboolean on_cap_press(GtkWidget *w, GdkEventButton *e, gpointer u) {
    (void)u; if (e->button != 1) { end_capture(TRUE, 0, 0, 0, 0, FALSE, 0, "", ""); return TRUE; }
    A.cap_drag = 1; A.cap_npts = 0; add_cap_pt(e->x, e->y); gtk_widget_queue_draw(w); return TRUE;
}

static gboolean on_cap_motion(GtkWidget *w, GdkEventMotion *e, gpointer u) {
    (void)u;
    if (!A.cap_drag) {
        int hit = hit_win(A.cap_geo.x + (int)e->x, A.cap_geo.y + (int)e->y);
        if (hit != A.cap_hov) { A.cap_hov = hit; gtk_widget_queue_draw(w); }
        return TRUE;
    }
    double dx = e->x - A.cap_px[A.cap_npts - 1], dy = e->y - A.cap_py[A.cap_npts - 1];
    if (dx * dx + dy * dy < 9.0) return TRUE;
    add_cap_pt(e->x, e->y);
    gtk_widget_queue_draw_area(w, (int)A.cap_minx - 16, (int)A.cap_miny - 16, (int)(A.cap_maxx - A.cap_minx) + 32, (int)(A.cap_maxy - A.cap_miny) + 32);
    return TRUE;
}

static gboolean on_cap_release(GtkWidget *w, GdkEventButton *e, gpointer u) {
    (void)w; (void)u; if (!A.cap_drag) return TRUE;
    add_cap_pt(e->x, e->y); cache_x11_windows();
    int hi = hit_win(A.cap_geo.x + (int)((A.cap_minx + A.cap_maxx) * 0.5), A.cap_geo.y + (int)((A.cap_miny + A.cap_maxy) * 0.5));
    Window wid = hi >= 0 ? A.cw[hi].id : 0;
    const char *app = hi >= 0 ? A.cw[hi].app : "Desktop", *title = hi >= 0 ? A.cw[hi].title : "";
    if ((A.cap_maxx - A.cap_minx) >= 16 && (A.cap_maxy - A.cap_miny) >= 16) {
        int x = A.cap_geo.x + (int)A.cap_minx - 18, y = A.cap_geo.y + (int)A.cap_miny - 18;
        int rw = (int)(A.cap_maxx - A.cap_minx) + 36, rh = (int)(A.cap_maxy - A.cap_miny) + 36;
        if (x < A.cap_geo.x) { rw -= (A.cap_geo.x - x); x = A.cap_geo.x; }
        if (y < A.cap_geo.y) { rh -= (A.cap_geo.y - y); y = A.cap_geo.y; }
        if (x + rw > A.cap_geo.x + A.cap_geo.width) rw = A.cap_geo.x + A.cap_geo.width - x;
        if (y + rh > A.cap_geo.y + A.cap_geo.height) rh = A.cap_geo.y + A.cap_geo.height - y;
        end_capture(FALSE, x, y, rw, rh, TRUE, wid, app, title);
    } else if (hi >= 0) end_capture(FALSE, A.cw[hi].x, A.cw[hi].y, A.cw[hi].w, A.cw[hi].h, FALSE, wid, app, title);
    else end_capture(FALSE, A.cap_geo.x, A.cap_geo.y, A.cap_geo.width, A.cap_geo.height, FALSE, 0, "Desktop", "");
    return TRUE;
}

static void start_capture(const char *req_id, const char *snap_path) {
    destroy_capture_win(); g_clear_pointer(&A.cap_req, g_free); g_clear_pointer(&A.cap_snap, g_free);
    A.cap_req = g_strdup(req_id); A.cap_snap = g_strdup(snap_path); A.cap_drag = A.cap_npts = 0; cache_x11_windows();
    GtkWidget *cw = A.cwin = gtk_window_new(GTK_WINDOW_POPUP);
    gtk_window_set_decorated(GTK_WINDOW(cw), FALSE); gtk_window_set_keep_above(GTK_WINDOW(cw), TRUE); gtk_widget_set_app_paintable(cw, TRUE);
    GdkVisual *vis = gdk_screen_get_rgba_visual(gtk_widget_get_screen(cw)); if (vis) gtk_widget_set_visual(cw, vis);
    GdkDisplay *d = gdk_display_get_default(); int nm = gdk_display_get_n_monitors(d);
    A.cap_geo = (GdkRectangle){0, 0, 1440, 900};
    for (int i = 0; i < nm; i++) {
        GdkRectangle r; gdk_monitor_get_geometry(gdk_display_get_monitor(d, i), &r);
        if (i == 0) A.cap_geo = r; else gdk_rectangle_union(&A.cap_geo, &r, &A.cap_geo);
    }
    gtk_window_move(GTK_WINDOW(cw), A.cap_geo.x, A.cap_geo.y);
    gtk_window_set_default_size(GTK_WINDOW(cw), A.cap_geo.width, A.cap_geo.height);
    gtk_widget_set_size_request(cw, A.cap_geo.width, A.cap_geo.height);
    gtk_widget_add_events(cw, GDK_BUTTON_PRESS_MASK | GDK_BUTTON_RELEASE_MASK | GDK_POINTER_MOTION_MASK | GDK_KEY_PRESS_MASK);
    g_signal_connect(cw, "draw", G_CALLBACK(on_cap_draw), NULL);
    g_signal_connect(cw, "key-press-event", G_CALLBACK(on_cap_key), NULL);
    g_signal_connect(cw, "button-press-event", G_CALLBACK(on_cap_press), NULL);
    g_signal_connect(cw, "motion-notify-event", G_CALLBACK(on_cap_motion), NULL);
    g_signal_connect(cw, "button-release-event", G_CALLBACK(on_cap_release), NULL);
    gtk_widget_show_all(cw);
    if (gtk_widget_get_window(cw)) {
        GdkCursor *cur = gdk_cursor_new_for_display(d, GDK_CROSSHAIR);
        gdk_window_set_cursor(gtk_widget_get_window(cw), cur); if (cur) g_object_unref(cur);
        GdkSeat *seat = gdk_display_get_default_seat(d);
        if (seat && gdk_seat_grab(seat, gtk_widget_get_window(cw), GDK_SEAT_CAPABILITY_ALL, FALSE, NULL, NULL, NULL, NULL) != GDK_GRAB_SUCCESS)
            end_capture(TRUE, 0, 0, 0, 0, FALSE, 0, "", "");
    }
}

static gboolean on_stdin(GIOChannel *ch, GIOCondition c, gpointer u) {
    (void)u;
    char *line = NULL; gsize n = 0;
    if ((c & (G_IO_HUP | G_IO_ERR)) || g_io_channel_read_line(ch, &line, &n, NULL, NULL) != G_IO_STATUS_NORMAL || !line) {
        destroy_capture_win(); gtk_main_quit(); return FALSE;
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
    } else if (t1 && t2 && strncmp(line, "CAPTURE\t", 8) == 0) {
        *t2 = 0; start_capture(t1 + 1, t2 + 1);
    } else if (strncmp(line, "CAPTURE_CANCEL", 14) == 0) {
        const char *req = (line[14] == '\t') ? line + 15 : "";
        if (A.cwin && (!*req || (A.cap_req && strcmp(A.cap_req, req) == 0)))
            end_capture(TRUE, 0, 0, 0, 0, FALSE, 0, "", "");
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

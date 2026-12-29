/* LocalSend native GTK4 client — talks to the shared Rust FFI library. */
#include <gtk/gtk.h>
#include <json-glib/json-glib.h>
#include "localsend_ffi.h"

typedef struct {
    GtkWidget *window;
    GtkWidget *status;
    GtkWidget *device_list;
    GtkWidget *selected_label;
    GtkWidget *message_view;
    GtkWidget *alias_entry;
    GtkWidget *dest_entry;
    GtkWidget *request_box;
    GtkWidget *request_title;
    GtkWidget *request_files;
    GtkWidget *progress_box;
    GtkWidget *progress_label;
    GtkWidget *progress_bar;
    GtkWidget *log_view;
    LsRuntime *rt;
    gchar *selected_fp;
    gchar *request_sid;
    gchar *config_dir;
    gchar *destination;
} App;

static App app;

static void append_log(const char *text, const char *level) {
    GtkTextBuffer *buf = gtk_text_view_get_buffer(GTK_TEXT_VIEW(app.log_view));
    GtkTextIter end;
    gchar *line = g_strdup_printf("[%s] [%s] %s\n",
                                  g_date_time_format(g_date_time_new_now_local(), "%H:%M:%S"),
                                  level ? level : "info", text);
    gtk_text_buffer_get_end_iter(buf, &end);
    gtk_text_buffer_insert(buf, &end, line, -1);
    g_free(line);
    GtkTextMark *mark = gtk_text_buffer_create_mark(buf, "end", &end, FALSE);
    gtk_text_view_scroll_to_mark(GTK_TEXT_VIEW(app.log_view), mark, 0.0, TRUE, 0.0, 1.0);
}

static const char *json_str(JsonObject *obj, const char *key, const char *fallback) {
    if (json_object_has_member(obj, key)) {
        const char *v = json_object_get_string_member(obj, key);
        if (v) return v;
    }
    return fallback;
}

static gint64 json_int(JsonObject *obj, const char *key) {
    return json_object_has_member(obj, key) ? json_object_get_int_member(obj, key) : 0;
}

static gchar *format_bytes(gint64 bytes) {
    double v = (double)bytes;
    const char *units[] = {"B", "KB", "MB", "GB"};
    int i = 0;
    while (v >= 1000 && i < 3) { v /= 1000; i++; }
    return i == 0 ? g_strdup_printf("%" G_GINT64_FORMAT " B", bytes)
                  : g_strdup_printf("%.1f %s", v, units[i]);
}

static void on_row_selected(GtkListBox *box, GtkListBoxRow *row, gpointer data) {
    (void)data;
    g_free(app.selected_fp);
    app.selected_fp = NULL;
    if (!row) {
        gtk_label_set_text(GTK_LABEL(app.selected_label), "（未选择设备）");
        return;
    }
    const char *fp = g_object_get_data(G_OBJECT(row), "fingerprint");
    const char *alias = g_object_get_data(G_OBJECT(row), "alias");
    const char *detail = g_object_get_data(G_OBJECT(row), "detail");
    if (fp) app.selected_fp = g_strdup(fp);
    gtk_label_set_text(GTK_LABEL(app.selected_label),
                       alias ? g_strdup_printf("%s · %s", alias, detail ? detail : "") : "（未知设备）");
}

static void update_devices(JsonArray *array) {
    gtk_list_box_remove_all(GTK_LIST_BOX(app.device_list));
    guint len = json_array_get_length(array);
    for (guint i = 0; i < len; i++) {
        JsonObject *d = json_array_get_object_element(array, i);
        const char *alias = json_str(d, "alias", "未知设备");
        const char *fp = json_str(d, "fingerprint", "");
        const char *host = json_str(d, "host", "");
        gint64 port = json_int(d, "port");
        gboolean paired = json_object_has_member(d, "paired") &&
                          json_object_get_boolean_member(d, "paired");
        gchar *detail = g_strdup_printf("%s:%" G_GINT64_FORMAT "%s",
                                        host, port, paired ? " ★" : "");
        gchar *label = g_strdup_printf("%s  (%s)", alias, detail);

        GtkWidget *row = gtk_list_box_row_new();
        gtk_list_box_row_set_child(GTK_LIST_BOX_ROW(row), gtk_label_new(label));
        g_object_set_data_full(G_OBJECT(row), "fingerprint", g_strdup(fp), g_free);
        g_object_set_data_full(G_OBJECT(row), "alias", g_strdup(alias), g_free);
        g_object_set_data_full(G_OBJECT(row), "detail", g_strdup(detail), g_free);
        gtk_list_box_append(GTK_LIST_BOX(app.device_list), row);
        g_free(label);
        g_free(detail);
    }
    gchar *status = g_strdup_printf("运行中 · 发现 %u 台设备", len);
    gtk_label_set_text(GTK_LABEL(app.status), status);
    g_free(status);
}

static void abort_request(void) {
    g_free(app.request_sid);
    app.request_sid = NULL;
    gtk_widget_set_visible(app.request_box, FALSE);
}

static void show_request(JsonObject *ev) {
    JsonArray *files = json_object_has_member(ev, "files")
                           ? json_object_get_array_member(ev, "files") : NULL;
    guint count = files ? json_array_get_length(files) : 0;
    gchar *total = format_bytes(json_int(ev, "total"));
    gchar *title = g_strdup_printf("来自 %s 的发送请求（%u 个文件，%s）",
                                   json_str(ev, "alias", "未知设备"), count, total);
    gtk_label_set_text(GTK_LABEL(app.request_title), title);
    GString *names = g_string_new("");
    for (guint i = 0; i < count && i < 5; i++) {
        JsonObject *f = json_array_get_object_element(files, i);
        if (names->len) g_string_append(names, "、");
        g_string_append(names, json_str(f, "name", ""));
    }
    if (count > 5) g_string_append(names, " …");
    gtk_label_set_text(GTK_LABEL(app.request_files), names->str);
    g_string_free(names, TRUE);
    g_free(app.request_sid);
    app.request_sid = g_strdup(json_str(ev, "session_id", ""));
    gtk_widget_set_visible(app.request_box, TRUE);
    g_free(title);
    g_free(total);
}

static void show_progress(JsonObject *ev) {
    double bytes = (double)json_int(ev, "bytes");
    double total = (double)json_int(ev, "total");
    gtk_progress_bar_set_fraction(GTK_PROGRESS_BAR(app.progress_bar),
                                  total > 0 ? MIN(1.0, bytes / total) : 0.0);
    gchar *b = format_bytes((gint64)bytes);
    gchar *t = format_bytes((gint64)total);
    gchar *label = g_strdup_printf("%s · %s · %s / %s",
                                   json_str(ev, "direction", ""),
                                   json_str(ev, "alias", ""), b, t);
    gtk_label_set_text(GTK_LABEL(app.progress_label), label);
    gtk_widget_set_visible(app.progress_box, TRUE);
    g_free(label);
    g_free(b);
    g_free(t);
}

static gboolean poll_events(gpointer data) {
    (void)data;
    if (!app.rt) return G_SOURCE_REMOVE;
    char *json = ls_poll_events(app.rt, 64);
    if (!json) return G_SOURCE_CONTINUE;
    JsonParser *parser = json_parser_new();
    if (json_parser_load_from_data(parser, json, -1, NULL)) {
        JsonNode *root = json_parser_get_root(parser);
        if (JSON_NODE_HOLDS_ARRAY(root)) {
            JsonArray *events = json_node_get_array(root);
            for (guint i = 0; i < json_array_get_length(events); i++) {
                JsonObject *ev = json_array_get_object_element(events, i);
                const char *type = json_str(ev, "type", "");
                if (g_strcmp0(type, "ready") == 0) {
                    gchar *s = g_strdup_printf("运行中 · %s · 端口 %" G_GINT64_FORMAT,
                                               json_str(ev, "alias", ""), json_int(ev, "port"));
                    gtk_label_set_text(GTK_LABEL(app.status), s);
                    g_free(s);
                } else if (g_strcmp0(type, "devices") == 0) {
                    update_devices(json_object_get_array_member(ev, "devices"));
                } else if (g_strcmp0(type, "receive_request") == 0) {
                    show_request(ev);
                } else if (g_strcmp0(type, "request_aborted") == 0) {
                    abort_request();
                    append_log("对方取消了发送请求", "warn");
                } else if (g_strcmp0(type, "progress") == 0) {
                    show_progress(ev);
                } else if (g_strcmp0(type, "transfer_done") == 0) {
                    gtk_widget_set_visible(app.progress_box, FALSE);
                    gchar *s = g_strdup_printf("%s 完成：%s · %s",
                                               json_str(ev, "direction", ""),
                                               json_object_get_boolean_member(ev, "success") ? "成功" : "失败",
                                               json_str(ev, "message", ""));
                    append_log(s, json_object_get_boolean_member(ev, "success") ? "info" : "warn");
                    g_free(s);
                } else if (g_strcmp0(type, "message") == 0) {
                    gchar *s = g_strdup_printf("来自 %s 的消息：%s",
                                               json_str(ev, "alias", ""), json_str(ev, "text", ""));
                    append_log(s, "info");
                    g_free(s);
                } else if (g_strcmp0(type, "log") == 0 || g_strcmp0(type, "error") == 0) {
                    append_log(json_str(ev, "message", ""), json_str(ev, "level", "info"));
                }
            }
        }
    }
    g_object_unref(parser);
    ls_free_string(json);
    return G_SOURCE_CONTINUE;
}

static void ensure_selected(void) {
    if (app.selected_fp) return;
    append_log("请先在左侧选择一台设备", "warn");
}

static void on_file_dialog_response(GtkNativeDialog *dialog, int response, gpointer data) {
    (void)data;
    if (response == GTK_RESPONSE_ACCEPT && app.rt && app.selected_fp) {
        gchar *fp = g_strdup(app.selected_fp);
        GListModel *files = gtk_file_chooser_get_files(GTK_FILE_CHOOSER(dialog));
        JsonBuilder *builder = json_builder_new();
        json_builder_begin_array(builder);
        for (guint i = 0; i < g_list_model_get_n_items(files); i++) {
            GFile *f = G_FILE(g_list_model_get_item(files, i));
            gchar *path = g_file_get_path(f);
            if (path) {
                json_builder_add_string_value(builder, path);
                g_free(path);
            }
            g_object_unref(f);
        }
        json_builder_end_array(builder);
        JsonGenerator *gen = json_generator_new();
        json_generator_set_root(gen, json_builder_get_root(builder));
        gchar *json = json_generator_to_data(gen, NULL);
        int rc = ls_send_files(app.rt, fp, json);
        if (rc != 0) append_log(ls_last_error(), "error");
        else append_log("开始发送所选文件", "info");
        g_free(json);
        g_free(fp);
        g_object_unref(gen);
        g_object_unref(builder);
        g_object_unref(files);
    }
    g_object_unref(dialog);
}

static void on_send_files(GtkWidget *widget, gpointer data) {
    (void)widget; (void)data;
    ensure_selected();
    if (!app.selected_fp || !app.rt) return;

    GtkFileChooserNative *dialog = gtk_file_chooser_native_new(
        "选择要发送的文件", GTK_WINDOW(app.window), GTK_FILE_CHOOSER_ACTION_OPEN, "发送", "取消");
    gtk_file_chooser_set_select_multiple(GTK_FILE_CHOOSER(dialog), TRUE);
    g_signal_connect(dialog, "response", G_CALLBACK(on_file_dialog_response), NULL);
    gtk_native_dialog_show(GTK_NATIVE_DIALOG(dialog));
}

static void on_send_text(GtkWidget *widget, gpointer data) {
    (void)widget; (void)data;
    ensure_selected();
    if (!app.selected_fp || !app.rt) return;
    GtkTextBuffer *buf = gtk_text_view_get_buffer(GTK_TEXT_VIEW(app.message_view));
    GtkTextIter start, end;
    gtk_text_buffer_get_bounds(buf, &start, &end);
    gchar *text = gtk_text_buffer_get_text(buf, &start, &end, FALSE);
    if (text && *text) {
        int rc = ls_send_text(app.rt, app.selected_fp, text);
        if (rc != 0) append_log(ls_last_error(), "error");
        else { gtk_text_buffer_set_text(buf, "", 0); append_log("已发送文本消息", "info"); }
    }
    g_free(text);
}

static void on_answer(GtkWidget *widget, gpointer data) {
    (void)widget;
    if (!app.request_sid || !app.rt) return;
    int decision = GPOINTER_TO_INT(data);
    int rc = ls_decide_receive(app.rt, app.request_sid, (guint8)decision);
    if (rc != 0) append_log(ls_last_error(), "error");
    abort_request();
}

static void on_pair(GtkWidget *widget, gpointer data) {
    (void)widget; (void)data;
    ensure_selected();
    if (!app.selected_fp || !app.rt) return;
    int rc = ls_pair_device(app.rt, app.selected_fp);
    if (rc != 0) append_log(ls_last_error(), "error");
    else append_log("已配对选中设备（后续自动接收）", "info");
}

static void on_save_settings(GtkWidget *widget, gpointer data) {
    (void)widget; (void)data;
    g_free(app.destination);
    app.destination = g_strdup(gtk_editable_get_text(GTK_EDITABLE(app.dest_entry)));
    const char *alias = gtk_editable_get_text(GTK_EDITABLE(app.alias_entry));
    if (alias && *alias) {
        gchar *path = g_build_filename(app.config_dir, "alias.txt", NULL);
        g_file_set_contents(path, alias, -1, NULL);
        g_free(path);
    }
    append_log("设置已保存（重启后生效）", "info");
}

static void activate(GtkApplication *gtk_app, gpointer data) {
    (void)data;
    app.config_dir = g_build_filename(g_get_user_config_dir(), "localsend-native", NULL);
    const char *xdg_download = g_get_user_special_dir(G_USER_DIRECTORY_DOWNLOAD);
    if (xdg_download) {
        app.destination = g_strdup(xdg_download);
    } else {
        app.destination = g_build_filename(g_get_home_dir(), "Downloads", NULL);
    }
    g_mkdir_with_parents(app.config_dir, 0700);
    g_mkdir_with_parents(app.destination, 0755);

    app.window = gtk_application_window_new(gtk_app);
    gtk_window_set_title(GTK_WINDOW(app.window), "LocalSend · 原生版");
    gtk_window_set_default_size(GTK_WINDOW(app.window), 900, 620);
    g_signal_connect(app.window, "close-request", G_CALLBACK(gtk_window_destroy), NULL);

    GtkWidget *root = gtk_box_new(GTK_ORIENTATION_VERTICAL, 10);
    gtk_widget_set_margin_start(root, 14);
    gtk_widget_set_margin_end(root, 14);
    gtk_widget_set_margin_top(root, 14);
    gtk_widget_set_margin_bottom(root, 14);
    gtk_window_set_child(GTK_WINDOW(app.window), root);

    app.status = gtk_label_new("正在启动…");
    gtk_widget_set_halign(app.status, GTK_ALIGN_START);
    gtk_box_append(GTK_BOX(root), app.status);

    GtkWidget *paned = gtk_paned_new(GTK_ORIENTATION_HORIZONTAL);
    gtk_paned_set_shrink_start_child(GTK_PANED(paned), FALSE);
    gtk_paned_set_shrink_end_child(GTK_PANED(paned), FALSE);
    gtk_box_append(GTK_BOX(root), paned);

    GtkWidget *left = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
    GtkWidget *left_label = gtk_label_new("附近设备");
    gtk_widget_set_halign(left_label, GTK_ALIGN_START);
    gtk_box_append(GTK_BOX(left), left_label);
    app.device_list = gtk_list_box_new();
    gtk_list_box_set_selection_mode(GTK_LIST_BOX(app.device_list), GTK_SELECTION_SINGLE);
    g_signal_connect(app.device_list, "row-selected", G_CALLBACK(on_row_selected), NULL);
    GtkWidget *left_scroll = gtk_scrolled_window_new();
    gtk_scrolled_window_set_child(GTK_SCROLLED_WINDOW(left_scroll), app.device_list);
    gtk_widget_set_vexpand(left_scroll, TRUE);
    gtk_box_append(GTK_BOX(left), left_scroll);
    gtk_paned_set_start_child(GTK_PANED(paned), left);

    GtkWidget *right = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
    gtk_widget_set_margin_start(right, 10);
    gtk_box_append(GTK_BOX(right), gtk_label_new("发送给选中设备"));
    app.selected_label = gtk_label_new("（未选择设备）");
    gtk_widget_set_halign(app.selected_label, GTK_ALIGN_START);
    gtk_box_append(GTK_BOX(right), app.selected_label);
    GtkWidget *send_files = gtk_button_new_with_label("选择文件并发送");
    g_signal_connect(send_files, "clicked", G_CALLBACK(on_send_files), NULL);
    gtk_box_append(GTK_BOX(right), send_files);
    gtk_box_append(GTK_BOX(right), gtk_label_new("或发送文本消息"));
    app.message_view = gtk_text_view_new();
    gtk_text_view_set_wrap_mode(GTK_TEXT_VIEW(app.message_view), GTK_WRAP_WORD_CHAR);
    GtkWidget *msg_frame = gtk_frame_new(NULL);
    gtk_frame_set_child(GTK_FRAME(msg_frame), app.message_view);
    gtk_widget_set_size_request(msg_frame, -1, 70);
    gtk_box_append(GTK_BOX(right), msg_frame);
    GtkWidget *send_text = gtk_button_new_with_label("发送文本");
    g_signal_connect(send_text, "clicked", G_CALLBACK(on_send_text), NULL);
    gtk_box_append(GTK_BOX(right), send_text);

    GtkWidget *pair = gtk_button_new_with_label("配对选中设备（自动接收）");
    g_signal_connect(pair, "clicked", G_CALLBACK(on_pair), NULL);
    gtk_box_append(GTK_BOX(right), pair);

    gtk_box_append(GTK_BOX(right), gtk_separator_new(GTK_ORIENTATION_HORIZONTAL));
    gtk_box_append(GTK_BOX(right), gtk_label_new("设备名称（重启生效）"));
    app.alias_entry = gtk_entry_new();
    gtk_editable_set_text(GTK_EDITABLE(app.alias_entry), g_get_host_name());
    gtk_box_append(GTK_BOX(right), app.alias_entry);
    gtk_box_append(GTK_BOX(right), gtk_label_new("接收目录（重启生效）"));
    app.dest_entry = gtk_entry_new();
    gtk_editable_set_text(GTK_EDITABLE(app.dest_entry), app.destination);
    gtk_box_append(GTK_BOX(right), app.dest_entry);
    GtkWidget *save = gtk_button_new_with_label("保存设置");
    g_signal_connect(save, "clicked", G_CALLBACK(on_save_settings), NULL);
    gtk_box_append(GTK_BOX(right), save);
    gtk_paned_set_end_child(GTK_PANED(paned), right);

    app.request_box = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    app.request_title = gtk_label_new("");
    app.request_files = gtk_label_new("");
    gtk_widget_set_halign(app.request_title, GTK_ALIGN_START);
    GtkWidget *req_text = gtk_box_new(GTK_ORIENTATION_VERTICAL, 2);
    gtk_box_append(GTK_BOX(req_text), app.request_title);
    gtk_box_append(GTK_BOX(req_text), app.request_files);
    gtk_box_append(GTK_BOX(app.request_box), req_text);
    GtkWidget *decline = gtk_button_new_with_label("拒绝");
    g_signal_connect(decline, "clicked", G_CALLBACK(on_answer), GINT_TO_POINTER(2));
    GtkWidget *accept = gtk_button_new_with_label("接受");
    g_signal_connect(accept, "clicked", G_CALLBACK(on_answer), GINT_TO_POINTER(1));
    GtkWidget *accept_pair = gtk_button_new_with_label("接受并配对");
    g_signal_connect(accept_pair, "clicked", G_CALLBACK(on_answer), GINT_TO_POINTER(3));
    gtk_box_append(GTK_BOX(app.request_box), decline);
    gtk_box_append(GTK_BOX(app.request_box), accept);
    gtk_box_append(GTK_BOX(app.request_box), accept_pair);
    gtk_widget_set_visible(app.request_box, FALSE);
    gtk_box_append(GTK_BOX(root), app.request_box);

    app.progress_box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 4);
    app.progress_label = gtk_label_new("");
    app.progress_bar = gtk_progress_bar_new();
    gtk_box_append(GTK_BOX(app.progress_box), app.progress_label);
    gtk_box_append(GTK_BOX(app.progress_box), app.progress_bar);
    gtk_widget_set_visible(app.progress_box, FALSE);
    gtk_box_append(GTK_BOX(root), app.progress_box);

    app.log_view = gtk_text_view_new();
    gtk_text_view_set_editable(GTK_TEXT_VIEW(app.log_view), FALSE);
    gtk_text_view_set_monospace(GTK_TEXT_VIEW(app.log_view), TRUE);
    GtkWidget *log_frame = gtk_frame_new(NULL);
    gtk_frame_set_child(GTK_FRAME(log_frame), app.log_view);
    gtk_widget_set_size_request(log_frame, -1, 110);
    gtk_box_append(GTK_BOX(root), log_frame);

    app.rt = ls_start(app.config_dir, g_get_host_name(), 53317, app.destination, 0);
    if (!app.rt) {
        gchar *err = ls_last_error();
        append_log(err ? err : "无法启动 Rust 核心", "error");
        g_free(err);
    } else {
        append_log("Rust 核心已启动", "info");
        g_timeout_add(200, poll_events, NULL);
    }

    gtk_window_present(GTK_WINDOW(app.window));
}

int main(int argc, char **argv) {
    GtkApplication *gtk_app = gtk_application_new("org.localsend.native", G_APPLICATION_DEFAULT_FLAGS);
    g_signal_connect(gtk_app, "activate", G_CALLBACK(activate), NULL);
    int status = g_application_run(G_APPLICATION(gtk_app), argc, argv);
    g_object_unref(gtk_app);
    if (app.rt) ls_stop(app.rt);
    g_free(app.config_dir);
    g_free(app.destination);
    g_free(app.selected_fp);
    g_free(app.request_sid);
    return status;
}

#ifndef F9_FFI_H
#define F9_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* TextCell style flags (mirroring f9_contracts::cell_flags) */
#define F9_CELL_FLAG_BOLD              (1u << 0)
#define F9_CELL_FLAG_ITALIC            (1u << 1)
#define F9_CELL_FLAG_UNDERLINE         (1u << 2)
#define F9_CELL_FLAG_STRIKETHROUGH     (1u << 3)
#define F9_CELL_FLAG_WIDE_CONTINUATION (1u << 4)
#define F9_CELL_FLAG_THIN_TOP_BORDER   (1u << 5)
#define F9_CELL_FLAG_F9_CHROME         (1u << 6)
#define F9_CELL_FLAG_F9_BUTTON         (1u << 7)
#define F9_CELL_FLAG_F9_CAPTION        (1u << 8)
#define F9_CELL_FLAG_F9_SURFACE_START  (1u << 9)
#define F9_CELL_FLAG_F9_FOCUSED        (1u << 10)
#define F9_CELL_FLAG_INPUT_CURSOR      (1u << 11)
/* Block caret: colors are already swapped, so draw no underline. */
#define F9_CELL_FLAG_INPUT_CURSOR_BLOCK (1u << 12)
#define F9_CELL_FLAG_KEYCAP            (1u << 13)
#define F9_CELL_FLAG_F9_BEAD           (1u << 14)

#define F9_THEME_SLOT_ALWAYS 0u
#define F9_THEME_SLOT_LIGHT  1u
#define F9_THEME_SLOT_DARK   2u

/* Modifier bitmask for key/mouse FFI */
#define F9_MOD_SHIFT         (1u << 0)
#define F9_MOD_CONTROL       (1u << 1)
#define F9_MOD_OPTION        (1u << 2)
#define F9_MOD_COMMAND       (1u << 3)
#define F9_MOD_RIGHT_CONTROL (1u << 4)
#define F9_MOD_RIGHT_OPTION  (1u << 5)

/* Key kinds passed to f9_runtime_send_key */
#define F9_KEY_CHAR                  0u
#define F9_KEY_FUNCTION              1u  /* codepoint = 1..20 */
#define F9_KEY_ENTER                 2u
#define F9_KEY_ESCAPE                3u
#define F9_KEY_BACKSPACE             4u
#define F9_KEY_DELETE                5u
#define F9_KEY_TAB                   6u
#define F9_KEY_UP                    7u
#define F9_KEY_DOWN                  8u
#define F9_KEY_LEFT                  9u
#define F9_KEY_RIGHT                 10u
#define F9_KEY_HOME                  11u
#define F9_KEY_END                   12u
#define F9_KEY_PAGE_UP               13u
#define F9_KEY_PAGE_DOWN             14u
#define F9_KEY_INSERT                15u
#define F9_KEY_STANDALONE_OPTION_TAP 16u
#define F9_KEY_KEYPAD_DIGIT          17u /* codepoint = 0..9 */
#define F9_KEY_KEYPAD_PLUS           18u
#define F9_KEY_KEYPAD_MINUS          19u
#define F9_KEY_KEYPAD_MULTIPLY       20u
#define F9_KEY_KEYPAD_DIVIDE         21u
#define F9_KEY_KEYPAD_DECIMAL        22u
#define F9_KEY_KEYPAD_EQUALS         23u
#define F9_KEY_KEYPAD_CLEAR          24u

/* Mouse event kinds passed to f9_runtime_send_mouse */
#define F9_MOUSE_DOWN   0u
#define F9_MOUSE_UP     1u
#define F9_MOUSE_SCROLL 2u
#define F9_MOUSE_DOUBLE_CLICK 3u

typedef struct F9RgbColor {
    uint8_t r;
    uint8_t g;
    uint8_t b;
    uint8_t a;
} F9RgbColor;

typedef struct F9TextCell {
    uint32_t codepoint;
    F9RgbColor fg;
    F9RgbColor bg;
    uint16_t flags;
    uint16_t grapheme_id;
} F9TextCell;

typedef struct F9DirtyRect {
    uint16_t x;
    uint16_t y;
    uint16_t width;
    uint16_t height;
} F9DirtyRect;

typedef struct F9GridView {
    const F9TextCell *cells;
    size_t len;
    uint16_t cols;
    uint16_t rows;
    uint64_t generation;
    const F9DirtyRect *dirty_rects;
    size_t dirty_rect_count;
} F9GridView;

typedef struct F9Runtime F9Runtime;

F9Runtime *f9_runtime_create(uint16_t cols, uint16_t rows);
F9Runtime *f9_runtime_create_with_themes(uint16_t cols, uint16_t rows, const char *themes_dir_utf8);
void f9_runtime_destroy(F9Runtime *runtime);
void f9_runtime_step_frame(F9Runtime *runtime);
// Milliseconds until a frame is due without a wake, or -1.
int64_t f9_runtime_next_frame_delay_ms(F9Runtime *runtime);
void f9_runtime_resize(F9Runtime *runtime, uint16_t cols, uint16_t rows);
F9GridView f9_runtime_grid_view(const F9Runtime *runtime);
size_t f9_runtime_module_count(const F9Runtime *runtime);

bool f9_runtime_set_theme(F9Runtime *runtime, const char *theme_name_utf8);
/* Call at startup and when the macOS appearance changes. Returns whether the theme changed. */
bool f9_runtime_set_dark_appearance(F9Runtime *runtime, bool dark);
bool f9_runtime_send_key(F9Runtime *runtime, uint32_t key_kind, uint32_t codepoint, uint8_t modifiers);
bool f9_runtime_send_text(F9Runtime *runtime, const uint8_t *utf8_ptr, size_t utf8_len);
void f9_runtime_set_ime_preedit(F9Runtime *runtime, const uint8_t *utf8_ptr, size_t utf8_len);
bool f9_runtime_send_mouse(
    F9Runtime *runtime,
    uint8_t mouse_kind,
    uint16_t col,
    uint16_t row,
    uint8_t button,
    uint8_t modifiers,
    int16_t delta_y
);
bool f9_runtime_focus_changed(F9Runtime *runtime, bool focused);
bool f9_runtime_modifiers_changed(F9Runtime *runtime, uint8_t modifiers);
bool f9_runtime_keybar_contains(const F9Runtime *runtime, uint16_t col, uint16_t row);
size_t f9_runtime_screen_selection_copy(
    const F9Runtime *runtime,
    uint16_t anchor_col,
    uint16_t anchor_row,
    uint16_t current_col,
    uint16_t current_row,
    bool block,
    uint8_t *out_buf,
    size_t out_cap
);
bool f9_runtime_take_quick_edit_request(F9Runtime *runtime);
/** Whether the mouse is to do anything; without it, start no screen selection either. */
bool f9_runtime_mouse_enabled(const F9Runtime *runtime);
/** Whether macOS should compose characters from Option now, instead of sending Option as a modifier. */
bool f9_runtime_option_types_text(const F9Runtime *runtime);
void f9_runtime_start_shell(F9Runtime *runtime);

/** Whether the app may terminate; otherwise F9 asks what would be lost and quits afterwards. */
bool f9_runtime_request_quit(F9Runtime *runtime);
void f9_runtime_open_sample_status_dialog(F9Runtime *runtime);
void f9_runtime_open_sample_copy_dialog(F9Runtime *runtime);

bool f9_runtime_apply_cli(
    F9Runtime *runtime,
    const char *const *argv,
    size_t argc,
    const uint8_t *piped_utf8,
    size_t piped_len
);
bool f9_runtime_open_file(
    F9Runtime *runtime,
    const char *path_utf8,
    bool edit_mode,
    size_t line
);
bool f9_runtime_open_diff(
    F9Runtime *runtime,
    const char *left_utf8,
    const char *right_utf8
);
bool f9_runtime_paste_text(
    F9Runtime *runtime,
    const uint8_t *utf8_ptr,
    size_t utf8_len
);
size_t f9_runtime_copy_active_text(
    const F9Runtime *runtime,
    uint8_t *out_buf,
    size_t out_cap
);
size_t f9_runtime_active_theme_assets_json(
    const F9Runtime *runtime,
    uint8_t *out_buf,
    size_t out_cap
);

typedef size_t (*F9AppsForFileFn)(const char *path_utf8, uint8_t *out_buf, size_t out_cap);
typedef bool (*F9OpenWithAppFn)(const char *app_path_utf8, const char *file_path_utf8);
typedef bool (*F9RevealInFinderFn)(const char *file_path_utf8);
typedef size_t (*F9KeychainReadFn)(const char *account_utf8, uint8_t *out_buf, size_t out_cap);
typedef void (*F9KeychainStoreFn)(const char *account_utf8, const char *secret_utf8);
typedef void (*F9UiActionFn)(uint32_t action_id);
typedef void (*F9WakeFn)(void);
typedef bool (*F9TrashItemFn)(const char *path_utf8);
typedef bool (*F9CreateAliasFn)(const char *target_utf8, const char *alias_utf8);
typedef size_t (*F9SpotlightSearchFn)(
    const char *root_utf8,
    const char *mask_utf8,
    size_t max_results,
    uint8_t *out_buf,
    size_t out_cap
);
/* Shows the application picker and returns at once; answer with f9_runtime_application_chosen. */
typedef void (*F9ChooseCustomAppFn)(uint64_t request);
typedef bool (*F9OpenDefaultFn)(const char *path_utf8);
typedef bool (*F9LaunchSudoHelperFn)(const char *socket_path_utf8, uint32_t allowed_uid, uint32_t idle_timeout_secs);
typedef bool (*F9SetClipboardFn)(const uint8_t *utf8_ptr, size_t utf8_len);
typedef void (*F9NotifyFn)(const uint8_t *title_ptr, size_t title_len, const uint8_t *body_ptr, size_t body_len);
typedef size_t (*F9GetClipboardFn)(uint8_t *out, size_t capacity);

/* UI action IDs surfaced to Swift host windows */
#define F9_UI_ACTION_OPEN_SETTINGS     1u
#define F9_UI_ACTION_OPEN_THEMES       2u
#define F9_UI_ACTION_OPEN_SITES        3u
#define F9_UI_ACTION_OPEN_USER_MENU    4u
#define F9_UI_ACTION_OPEN_ABOUT        5u
#define F9_UI_ACTION_QUIT              6u
#define F9_UI_ACTION_TOGGLE_MAXIMIZED  7u
#define F9_UI_ACTION_TOGGLE_FULLSCREEN 8u

void f9_register_open_with_callbacks(
    F9AppsForFileFn apps_for_file,
    F9OpenWithAppFn open_with_app,
    F9RevealInFinderFn reveal_in_finder
);

void f9_register_keychain_callback(F9KeychainReadFn read_secret,
                                   F9KeychainStoreFn store_secret);
void f9_register_ui_action_callback(F9UiActionFn on_ui_action);
// Called from any thread; only schedule f9_runtime_step_frame on the main thread.
void f9_register_wake_callback(F9WakeFn on_wake);
void f9_register_mac_fs_callbacks(
    F9TrashItemFn trash_item,
    F9CreateAliasFn create_alias,
    F9SpotlightSearchFn spotlight_search
);
void f9_register_app_chooser_callbacks(
    F9ChooseCustomAppFn choose_custom_app,
    F9OpenDefaultFn open_default
);
/* A null path means nothing was picked. */
void f9_runtime_application_chosen(F9Runtime *runtime, uint64_t request, const char *app_path_utf8);
void f9_register_sudo_launcher_callback(F9LaunchSudoHelperFn launch_sudo_helper);
void f9_register_clipboard_callback(F9SetClipboardFn set_clipboard);
void f9_register_notification_callback(F9NotifyFn notify);
void f9_register_get_clipboard_callback(F9GetClipboardFn read_clipboard);

/* Typed Config & Theme Customizer DTO bridge */
bool f9_runtime_set_config_root(F9Runtime *runtime, const char *config_root_utf8);
/* Returns the required byte count. Writes the snapshot when out_cap is sufficient. */
size_t f9_runtime_config_snapshot_json(const F9Runtime *runtime, bool include_catalog, uint8_t *out_buf, size_t out_cap);
size_t f9_runtime_about_json(const F9Runtime *runtime, uint8_t *out_buf, size_t out_cap);
size_t f9_netfs_ssh_aliases_json(uint8_t *out_buf, size_t out_cap);
size_t f9_netfs_ssh_resolve_json(
    const char *host_utf8,
    const char *user_utf8,
    uint16_t port,
    uint8_t *out_buf,
    size_t out_cap
);
/* The theme functions take the F9_THEME_SLOT_* the theme is for. */
size_t f9_runtime_load_theme_json(
    const F9Runtime *runtime,
    uint32_t slot,
    const char *theme_name_utf8,
    uint8_t *out_buf,
    size_t out_cap
);
bool f9_runtime_preview_theme_json(F9Runtime *runtime, uint32_t slot, const uint8_t *json_utf8, size_t json_len);
bool f9_runtime_revert_theme_preview(F9Runtime *runtime);
bool f9_runtime_save_theme_json(
    F9Runtime *runtime,
    uint32_t slot,
    const uint8_t *json_utf8,
    size_t json_len,
    const char *source_theme_name_utf8
);
bool f9_runtime_commit_settings_json(F9Runtime *runtime, const uint8_t *json_utf8, size_t json_len);
bool f9_runtime_commit_sites_json(F9Runtime *runtime, const uint8_t *json_utf8, size_t json_len);
bool f9_runtime_commit_associations_json(F9Runtime *runtime, const uint8_t *json_utf8, size_t json_len);
bool f9_runtime_commit_user_menu_json(F9Runtime *runtime, const uint8_t *json_utf8, size_t json_len);
bool f9_runtime_connect_site(F9Runtime *runtime, const char *site_name_utf8);
size_t f9_runtime_localize_text(
    const F9Runtime *runtime,
    const char *key_utf8,
    uint8_t *out_buf,
    size_t out_cap
);

#ifdef __cplusplus
}
#endif

#endif /* F9_FFI_H */

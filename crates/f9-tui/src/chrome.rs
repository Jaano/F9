//! Theme-aware chrome primitives for the **NU8** and **F9 Classic** designs.
//!
//! Draws outer/inner boxes (with optional `thin_panel_top`), scrollbars, 3D button shadows,
//! checkboxes, radios, progress bars, drop shadows, hotkey labels, and function keybars,
//! using 1-cell `U+E000..=U+E0FF` PUA glyphs when enabled or classic box-drawing fallbacks.

use f9_contracts::{
    CellGrid, ChromeStyle, CustomGlyph, RgbColor, TextCell, ThemeChromeSpec, ThemeSpec, cell_flags,
};

use crate::buffer::{Rect, fill_rect, put_str_clipped, str_display_width};
use crate::keybar::{FUNCTION_KEYS, keybar_slot};

/// Foreground/background pair resolved to 24-bit sRGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorPair {
    pub fg: RgbColor,
    pub bg: RgbColor,
}

impl ColorPair {
    #[must_use]
    pub const fn new(fg: RgbColor, bg: RgbColor) -> Self {
        Self { fg, bg }
    }
}

/// Resolved color palette and chrome switches derived from a [`ThemeSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePalette {
    pub name: String,
    pub chrome: ThemeChromeSpec,
    pub panel_box: ColorPair,
    pub panel_title: ColorPair,
    pub panel_title_selected: ColorPair,
    pub panel_text: ColorPair,
    pub panel_text_highlight: ColorPair,
    pub panel_text_selected: ColorPair,
    pub panel_cursor: ColorPair,
    pub panel_cursor_selected: ColorPair,
    pub panel_scrollbar: ColorPair,
    pub dialog_box: ColorPair,
    pub dialog_title: ColorPair,
    pub dialog_text: ColorPair,
    pub dialog_text_highlight: ColorPair,
    pub dialog_disabled: ColorPair,
    pub dialog_edit: ColorPair,
    pub dialog_edit_selected: ColorPair,
    pub dialog_button: ColorPair,
    pub dialog_button_highlight: ColorPair,
    pub dialog_button_selected: ColorPair,
    pub dialog_button_highlight_selected: ColorPair,
    pub dialog_default_button: ColorPair,
    pub dialog_default_button_highlight: ColorPair,
    pub dialog_default_button_selected: ColorPair,
    pub dialog_default_button_highlight_selected: ColorPair,
    pub dialog_list: ColorPair,
    pub dialog_list_selected: ColorPair,
    /// The selected row of a list without focus.
    pub dialog_list_unfocused: ColorPair,
    pub warn_box: ColorPair,
    pub warn_title: ColorPair,
    pub warn_text: ColorPair,
    pub warn_text_highlight: ColorPair,
    pub warn_disabled: ColorPair,
    pub warn_edit: ColorPair,
    pub warn_edit_selected: ColorPair,
    pub warn_button: ColorPair,
    pub warn_button_highlight: ColorPair,
    pub warn_button_selected: ColorPair,
    pub warn_button_highlight_selected: ColorPair,
    pub warn_default_button: ColorPair,
    pub warn_default_button_highlight: ColorPair,
    pub warn_default_button_selected: ColorPair,
    pub warn_default_button_highlight_selected: ColorPair,
    pub warn_list: ColorPair,
    pub warn_list_selected: ColorPair,
    pub warn_list_unfocused: ColorPair,
    pub menu_box: ColorPair,
    pub menu_title: ColorPair,
    pub menu_text: ColorPair,
    pub menu_text_selected: ColorPair,
    pub menu_text_disabled: ColorPair,
    pub menu_highlight: ColorPair,
    pub menu_highlight_selected: ColorPair,
    pub hmenu_text: ColorPair,
    pub hmenu_text_selected: ColorPair,
    pub hmenu_highlight: ColorPair,
    pub hmenu_highlight_selected: ColorPair,
    pub keybar_num: ColorPair,
    pub keybar_text: ColorPair,
    pub command_line: ColorPair,
    /// Default colors of terminal output.
    pub user_screen: ColorPair,
    pub editor: DocumentColors,
    pub viewer: DocumentColors,
    pub diff: DiffColors,
}

/// Row backgrounds of Compare files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffColors {
    pub added: RgbColor,
    pub removed: RgbColor,
    pub changed: RgbColor,
    /// Changed characters inside a changed line.
    pub changed_inline: RgbColor,
}

impl DiffColors {
    /// Tints of the document background, for themes that name no diff colors.
    #[must_use]
    pub fn over(background: RgbColor) -> Self {
        let amber = RgbColor::rgb(170, 130, 20);
        Self {
            added: blend(background, RgbColor::rgb(40, 150, 60), 128),
            removed: blend(background, RgbColor::rgb(190, 40, 40), 128),
            changed: blend(background, amber, 128),
            changed_inline: blend(background, amber, 208),
        }
    }
}

/// Mixes `alpha` 256ths of `tint` into `base`.
#[must_use]
pub fn blend(base: RgbColor, tint: RgbColor, alpha: u16) -> RgbColor {
    let mix = |from: u8, to: u8| {
        let mixed = u16::from(from) * (256 - alpha) + u16::from(to) * alpha;
        u8::try_from(mixed >> 8).unwrap_or(u8::MAX)
    };
    RgbColor::rgb(
        mix(base.r, tint.r),
        mix(base.g, tint.g),
        mix(base.b, tint.b),
    )
}

/// Colors of a full-screen text document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentColors {
    pub text: ColorPair,
    pub selected: ColorPair,
    pub status: ColorPair,
    pub line_number: ColorPair,
    pub scrollbar: ColorPair,
}

impl ThemePalette {
    /// Default built-in **NU8** palette matching `themes/NU8.toml`.
    #[must_use]
    pub fn nu8_default() -> Self {
        let nu8_blue = RgbColor::rgb(0x40, 0x38, 0xCC);
        let white = RgbColor::rgb(0xF3, 0xF4, 0xFF);
        let black = RgbColor::rgb(0x11, 0x13, 0x29);
        let light_gray = RgbColor::rgb(0xC3, 0xC9, 0xE9);
        let dark_gray = RgbColor::rgb(0x5C, 0x67, 0x8A);
        let muted_blue = RgbColor::rgb(0x30, 0x2E, 0x73);
        let yellow = RgbColor::rgb(0xFF, 0xE6, 0x8D);
        let light_cyan = RgbColor::rgb(0x78, 0xF5, 0xF8);
        let red = RgbColor::rgb(0x86, 0x24, 0x4A);
        let light_red = RgbColor::rgb(0xFF, 0x8D, 0x9F);
        let warn_red = RgbColor::rgb(0x79, 0x23, 0x3E);
        let marked_row = RgbColor::rgb(0x33, 0x29, 0x8F);
        let marked_cursor_text = RgbColor::rgb(0x15, 0x13, 0x29);

        Self {
            name: "NU8".to_owned(),
            chrome: ThemeChromeSpec {
                style: ChromeStyle::Nu8,
                procedural_box_drawing: true,
                button_shadows: true,
                graphical_controls: true,
                graphical_scrollbars: true,
                thin_panel_top: false,
                pixel_art_scaling: false,
            },
            panel_box: ColorPair::new(white, nu8_blue),
            panel_title: ColorPair::new(nu8_blue, white),
            panel_title_selected: ColorPair::new(nu8_blue, white),
            panel_text: ColorPair::new(white, nu8_blue),
            panel_text_highlight: ColorPair::new(light_cyan, nu8_blue),
            panel_text_selected: ColorPair::new(yellow, marked_row),
            panel_cursor: ColorPair::new(yellow, black),
            panel_cursor_selected: ColorPair::new(marked_cursor_text, yellow),
            panel_scrollbar: ColorPair::new(white, nu8_blue),
            dialog_box: ColorPair::new(white, nu8_blue),
            dialog_title: ColorPair::new(nu8_blue, white),
            dialog_text: ColorPair::new(white, nu8_blue),
            dialog_text_highlight: ColorPair::new(light_red, nu8_blue),
            dialog_disabled: ColorPair::new(muted_blue, nu8_blue),
            dialog_edit: ColorPair::new(white, black),
            dialog_edit_selected: ColorPair::new(black, light_gray),
            dialog_button: ColorPair::new(black, light_gray),
            dialog_button_highlight: ColorPair::new(red, light_gray),
            dialog_button_selected: ColorPair::new(nu8_blue, white),
            dialog_button_highlight_selected: ColorPair::new(red, white),
            dialog_default_button: ColorPair::new(black, light_gray),
            dialog_default_button_highlight: ColorPair::new(red, light_gray),
            dialog_default_button_selected: ColorPair::new(nu8_blue, white),
            dialog_default_button_highlight_selected: ColorPair::new(red, white),
            dialog_list: ColorPair::new(white, nu8_blue),
            dialog_list_selected: ColorPair::new(yellow, black),
            dialog_list_unfocused: ColorPair::new(nu8_blue, white),
            warn_box: ColorPair::new(white, warn_red),
            warn_title: ColorPair::new(warn_red, white),
            warn_text: ColorPair::new(white, warn_red),
            warn_text_highlight: ColorPair::new(yellow, warn_red),
            warn_disabled: ColorPair::new(light_gray, warn_red),
            warn_edit: ColorPair::new(white, black),
            warn_edit_selected: ColorPair::new(black, light_gray),
            warn_button: ColorPair::new(black, light_gray),
            warn_button_highlight: ColorPair::new(red, light_gray),
            warn_button_selected: ColorPair::new(warn_red, white),
            warn_button_highlight_selected: ColorPair::new(red, white),
            warn_default_button: ColorPair::new(black, light_gray),
            warn_default_button_highlight: ColorPair::new(red, light_gray),
            warn_default_button_selected: ColorPair::new(warn_red, white),
            warn_default_button_highlight_selected: ColorPair::new(red, white),
            warn_list: ColorPair::new(white, warn_red),
            warn_list_selected: ColorPair::new(black, light_gray),
            warn_list_unfocused: ColorPair::new(warn_red, white),
            menu_box: ColorPair::new(black, white),
            menu_title: ColorPair::new(white, black),
            menu_text: ColorPair::new(black, white),
            menu_text_selected: ColorPair::new(white, black),
            menu_text_disabled: ColorPair::new(light_gray, white),
            menu_highlight: ColorPair::new(red, white),
            menu_highlight_selected: ColorPair::new(light_red, black),
            hmenu_text: ColorPair::new(white, black),
            hmenu_text_selected: ColorPair::new(white, dark_gray),
            hmenu_highlight: ColorPair::new(light_red, black),
            hmenu_highlight_selected: ColorPair::new(yellow, dark_gray),
            keybar_num: ColorPair::new(red, light_gray),
            keybar_text: ColorPair::new(black, light_gray),
            command_line: ColorPair::new(light_gray, black),
            user_screen: ColorPair::new(
                RgbColor::rgb(0xC3, 0xC9, 0xE9),
                RgbColor::rgb(0x11, 0x13, 0x29),
            ),
            diff: DiffColors::over(nu8_blue),
            editor: DocumentColors {
                text: ColorPair::new(white, nu8_blue),
                selected: ColorPair::new(black, light_gray),
                status: ColorPair::new(nu8_blue, white),
                line_number: ColorPair::new(light_cyan, nu8_blue),
                scrollbar: ColorPair::new(light_cyan, nu8_blue),
            },
            viewer: DocumentColors {
                text: ColorPair::new(white, nu8_blue),
                selected: ColorPair::new(black, light_gray),
                status: ColorPair::new(nu8_blue, white),
                line_number: ColorPair::new(light_cyan, nu8_blue),
                scrollbar: ColorPair::new(light_cyan, nu8_blue),
            },
        }
    }

    /// Default built-in **F9 Classic** palette using the shared F9 chrome.
    /// The palette a warning dialog draws with: every dialog color from `WarnDialog.*`.
    #[must_use]
    pub fn for_warning(&self) -> Self {
        Self {
            dialog_box: self.warn_box,
            dialog_title: self.warn_title,
            dialog_text: self.warn_text,
            dialog_text_highlight: self.warn_text_highlight,
            dialog_disabled: self.warn_disabled,
            dialog_edit: self.warn_edit,
            dialog_edit_selected: self.warn_edit_selected,
            dialog_button: self.warn_button,
            dialog_button_highlight: self.warn_button_highlight,
            dialog_button_selected: self.warn_button_selected,
            dialog_button_highlight_selected: self.warn_button_highlight_selected,
            dialog_default_button: self.warn_default_button,
            dialog_default_button_highlight: self.warn_default_button_highlight,
            dialog_default_button_selected: self.warn_default_button_selected,
            dialog_default_button_highlight_selected: self.warn_default_button_highlight_selected,
            dialog_list: self.warn_list,
            dialog_list_selected: self.warn_list_selected,
            dialog_list_unfocused: self.warn_list_unfocused,
            ..self.clone()
        }
    }

    #[must_use]
    pub fn classic_default() -> Self {
        let mut p = Self::nu8_default();
        let classic_blue = RgbColor::rgb(0x13, 0x34, 0x7B);
        let title_blue = RgbColor::rgb(0x18, 0x2E, 0x61);
        let title_cyan = RgbColor::rgb(0x9A, 0xDD, 0xE4);
        let title_navy = RgbColor::rgb(0x14, 0x29, 0x4B);
        let cyan = RgbColor::rgb(0x73, 0xCD, 0xCF);
        let light_cyan = RgbColor::rgb(0x8C, 0xEA, 0xF4);
        let border_blue = RgbColor::rgb(0x81, 0xBA, 0xDB);
        let black = RgbColor::rgb(0x11, 0x21, 0x39);
        let white = RgbColor::rgb(0xF5, 0xF9, 0xFF);
        let yellow = RgbColor::rgb(0xF5, 0xD3, 0x77);
        let light_gray = RgbColor::rgb(0xCB, 0xD5, 0xE4);
        let field = RgbColor::rgb(0xE6, 0xED, 0xF6);
        let button = RgbColor::rgb(0xDE, 0xE8, 0xF1);
        let default_button = RgbColor::rgb(0xB4, 0xD3, 0xE5);
        let plum = RgbColor::rgb(0x61, 0x2C, 0x4A);
        let marked_text = RgbColor::rgb(0xFF, 0xE1, 0x90);
        let marked_row = RgbColor::rgb(0x23, 0x44, 0x80);
        let marked_cursor = RgbColor::rgb(0xFF, 0xE3, 0xA0);
        let marked_cursor_text = RgbColor::rgb(0x4A, 0x2C, 0x0D);
        let cursor = RgbColor::rgb(0xA3, 0xE5, 0xEA);

        "F9 Classic".clone_into(&mut p.name);
        p.chrome.style = ChromeStyle::F9;
        p.chrome.button_shadows = false;
        p.panel_box = ColorPair::new(border_blue, classic_blue);
        p.panel_title = ColorPair::new(light_cyan, title_blue);
        p.panel_title_selected = ColorPair::new(title_navy, title_cyan);
        p.panel_text = ColorPair::new(RgbColor::rgb(0xD8, 0xF4, 0xFC), classic_blue);
        p.panel_text_selected = ColorPair::new(marked_text, marked_row);
        p.panel_cursor = ColorPair::new(black, cursor);
        p.panel_cursor_selected = ColorPair::new(marked_cursor_text, marked_cursor);
        p.panel_scrollbar = ColorPair::new(
            RgbColor::rgb(0x8A, 0xC3, 0xD8),
            RgbColor::rgb(0x1C, 0x3B, 0x72),
        );
        p.dialog_box = ColorPair::new(black, light_gray);
        p.dialog_title = ColorPair::new(black, light_gray);
        p.dialog_text = ColorPair::new(black, light_gray);
        p.dialog_text_highlight = ColorPair::new(yellow, light_gray);
        p.dialog_edit = ColorPair::new(black, field);
        p.dialog_button = ColorPair::new(black, button);
        p.dialog_button_highlight = ColorPair::new(plum, light_gray);
        p.dialog_button_selected = ColorPair::new(black, cyan);
        p.dialog_default_button = ColorPair::new(black, default_button);
        p.dialog_default_button_highlight = ColorPair::new(plum, light_gray);
        p.dialog_default_button_selected = ColorPair::new(black, cyan);
        p.dialog_default_button_highlight_selected =
            ColorPair::new(RgbColor::rgb(0x37, 0x24, 0x4E), cyan);
        p.menu_box = ColorPair::new(white, cyan);
        p.menu_title = ColorPair::new(black, cyan);
        p.menu_text = ColorPair::new(black, cyan);
        p.menu_text_selected = ColorPair::new(white, black);
        p.keybar_num = ColorPair::new(light_gray, black);
        p.keybar_text = ColorPair::new(black, cyan);
        p.editor = DocumentColors {
            text: ColorPair::new(light_cyan, classic_blue),
            selected: ColorPair::new(black, cyan),
            status: ColorPair::new(black, RgbColor::rgb(0xA5, 0xBD, 0xDE)),
            line_number: ColorPair::new(yellow, classic_blue),
            scrollbar: ColorPair::new(light_cyan, classic_blue),
        };
        p.viewer = p.editor;
        p.diff = DiffColors::over(classic_blue);
        p.user_screen = ColorPair::new(light_gray, black);
        p
    }

    /// Resolves a [`ThemePalette`] from any loaded TOML [`ThemeSpec`].
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn from_theme(theme: &ThemeSpec) -> Self {
        let base = Self::nu8_default();
        let lookup = |role: &str, fallback: ColorPair| -> ColorPair {
            theme
                .colors
                .ui
                .get(role)
                .and_then(|pair| Some(ColorPair::new(pair.fg_rgb()?, pair.bg_rgb()?)))
                .unwrap_or(fallback)
        };
        let default_hl = theme.highlights.default_rule();
        let from_default_hl =
            |state: f9_contracts::HighlightState, fallback: ColorPair| -> ColorPair {
                let Some(rule) = default_hl else {
                    return fallback;
                };
                let fg = rule
                    .fg_hex(f9_contracts::HighlightTarget::File, state)
                    .and_then(RgbColor::from_hex)
                    .unwrap_or(fallback.fg);
                let bg = rule
                    .bg_hex(f9_contracts::HighlightTarget::File, state)
                    .and_then(RgbColor::from_hex)
                    .unwrap_or(fallback.bg);
                ColorPair::new(fg, bg)
            };

        let panel_box = lookup("Panel.Box", base.panel_box);
        let document = |prefix: &str| {
            let text = lookup(
                &format!("{prefix}.Text"),
                ColorPair::new(base.editor.text.fg, panel_box.bg),
            );
            DocumentColors {
                text,
                selected: lookup(&format!("{prefix}.Text.Selected"), base.editor.selected),
                status: lookup(&format!("{prefix}.Status"), base.editor.status),
                scrollbar: lookup(&format!("{prefix}.Scrollbar"), text),
                line_number: lookup(
                    &format!("{prefix}.LineNumber"),
                    lookup(
                        "Editor.LineNumber",
                        ColorPair::new(base.editor.line_number.fg, text.bg),
                    ),
                ),
            }
        };
        // The list colors swapped stay visible without looking focused.
        let unfocused = |prefix: &str, fallback: ColorPair| {
            let text = lookup(&format!("{prefix}.List.Text"), fallback);
            if text.fg.contrast(text.bg) >= 4.5 {
                ColorPair::new(text.bg, text.fg)
            } else {
                lookup(&format!("{prefix}.List.Text.Selected"), fallback)
            }
        };
        let fallback_normal = lookup(
            "Panel.Text",
            ColorPair::new(base.panel_text.fg, panel_box.bg),
        );
        let fallback_selected = lookup("Panel.Text.Selected", base.panel_text_selected);
        let fallback_cursor = lookup("Panel.Cursor", base.panel_cursor);
        let fallback_cursor_sel = lookup("Panel.Cursor.Selected", base.panel_cursor_selected);

        let editor = document("Editor");
        let tints = DiffColors::over(editor.text.bg);
        let tone = |role: &str, fallback: RgbColor| {
            theme
                .colors
                .ui
                .get(role)
                .and_then(f9_contracts::ThemeColorPair::bg_rgb)
                .unwrap_or(fallback)
        };
        Self {
            name: theme.manifest.name.clone(),
            chrome: theme.manifest.chrome.clone(),
            panel_box,
            panel_title: lookup("Panel.Title", base.panel_title),
            panel_title_selected: lookup("Panel.Title.Selected", base.panel_title_selected),
            panel_text: from_default_hl(f9_contracts::HighlightState::Normal, fallback_normal),
            panel_text_highlight: lookup("Panel.Text.Highlight", base.panel_text_highlight),
            panel_text_selected: from_default_hl(
                f9_contracts::HighlightState::Selected,
                fallback_selected,
            ),
            panel_cursor: from_default_hl(f9_contracts::HighlightState::Cursor, fallback_cursor),
            panel_cursor_selected: from_default_hl(
                f9_contracts::HighlightState::SelectedCursor,
                fallback_cursor_sel,
            ),
            panel_scrollbar: lookup("Panel.Scrollbar", base.panel_scrollbar),
            dialog_box: lookup("Dialog.Box", base.dialog_box),
            dialog_title: lookup("Dialog.Box.Title", base.dialog_title),
            dialog_text: lookup("Dialog.Text", base.dialog_text),
            dialog_text_highlight: lookup("Dialog.Text.Highlight", base.dialog_text_highlight),
            dialog_disabled: lookup("Dialog.Disabled", base.dialog_disabled),
            dialog_edit: lookup("Dialog.Edit", base.dialog_edit),
            dialog_edit_selected: lookup("Dialog.Edit.Selected", base.dialog_edit_selected),
            dialog_button: lookup("Dialog.Button", base.dialog_button),
            dialog_button_highlight: lookup(
                "Dialog.Button.Highlight",
                base.dialog_button_highlight,
            ),
            dialog_button_selected: lookup("Dialog.Button.Selected", base.dialog_button_selected),
            dialog_button_highlight_selected: lookup(
                "Dialog.Button.Highlight.Selected",
                base.dialog_button_highlight_selected,
            ),
            dialog_default_button: lookup("Dialog.DefaultButton", base.dialog_default_button),
            dialog_default_button_highlight: lookup(
                "Dialog.DefaultButton.Highlight",
                lookup(
                    "Dialog.Button.Highlight",
                    base.dialog_default_button_highlight,
                ),
            ),
            dialog_default_button_selected: lookup(
                "Dialog.DefaultButton.Selected",
                base.dialog_default_button_selected,
            ),
            dialog_default_button_highlight_selected: lookup(
                "Dialog.DefaultButton.Highlight.Selected",
                lookup(
                    "Dialog.Button.Highlight.Selected",
                    base.dialog_default_button_highlight_selected,
                ),
            ),
            dialog_list: lookup("Dialog.List.Text", base.dialog_list),
            dialog_list_selected: lookup("Dialog.List.Text.Selected", base.dialog_list_selected),
            dialog_list_unfocused: unfocused("Dialog", base.dialog_list_unfocused),
            warn_box: lookup("WarnDialog.Box", base.warn_box),
            warn_title: lookup("WarnDialog.Box.Title", base.warn_title),
            warn_text: lookup("WarnDialog.Text", base.warn_text),
            warn_text_highlight: lookup("WarnDialog.Text.Highlight", base.warn_text_highlight),
            warn_disabled: lookup("WarnDialog.Disabled", base.warn_disabled),
            warn_edit: lookup("WarnDialog.Edit", base.warn_edit),
            warn_edit_selected: lookup("WarnDialog.Edit.Selected", base.warn_edit_selected),
            warn_button: lookup("WarnDialog.Button", base.warn_button),
            warn_button_highlight: lookup(
                "WarnDialog.Button.Highlight",
                base.warn_button_highlight,
            ),
            warn_button_selected: lookup("WarnDialog.Button.Selected", base.warn_button_selected),
            warn_button_highlight_selected: lookup(
                "WarnDialog.Button.Highlight.Selected",
                base.warn_button_highlight_selected,
            ),
            warn_default_button: lookup("WarnDialog.DefaultButton", base.warn_default_button),
            warn_default_button_highlight: lookup(
                "WarnDialog.DefaultButton.Highlight",
                base.warn_default_button_highlight,
            ),
            warn_default_button_selected: lookup(
                "WarnDialog.DefaultButton.Selected",
                base.warn_default_button_selected,
            ),
            warn_default_button_highlight_selected: lookup(
                "WarnDialog.DefaultButton.Highlight.Selected",
                base.warn_default_button_highlight_selected,
            ),
            warn_list: lookup("WarnDialog.List.Text", base.warn_list),
            warn_list_selected: lookup("WarnDialog.List.Text.Selected", base.warn_list_selected),
            warn_list_unfocused: unfocused("WarnDialog", base.warn_list_unfocused),
            menu_box: lookup("Menu.Box", base.menu_box),
            menu_title: lookup("Menu.Title", base.menu_title),
            menu_text: lookup("Menu.Text", base.menu_text),
            menu_text_selected: lookup("Menu.Text.Selected", base.menu_text_selected),
            menu_text_disabled: lookup("Menu.Text.Disabled", base.menu_text_disabled),
            menu_highlight: lookup("Menu.Highlight", base.menu_highlight),
            menu_highlight_selected: lookup(
                "Menu.Highlight.Selected",
                base.menu_highlight_selected,
            ),
            hmenu_text: lookup("HMenu.Text", base.hmenu_text),
            hmenu_text_selected: lookup("HMenu.Text.Selected", base.hmenu_text_selected),
            hmenu_highlight: lookup("HMenu.Highlight", base.hmenu_highlight),
            hmenu_highlight_selected: lookup(
                "HMenu.Highlight.Selected",
                base.hmenu_highlight_selected,
            ),
            keybar_num: lookup("Keybar.Num", base.keybar_num),
            keybar_text: lookup("Keybar.Text", base.keybar_text),
            command_line: lookup("CommandLine", base.command_line),
            user_screen: lookup("CommandLine.UserScreen", base.user_screen),
            editor,
            diff: DiffColors {
                added: tone("Diff.Added", tints.added),
                removed: tone("Diff.Removed", tints.removed),
                changed: tone("Diff.Changed", tints.changed),
                changed_inline: tone("Diff.Changed.Inline", tints.changed_inline),
            },
            viewer: document("Viewer"),
        }
    }
}

/// Visual state of a dialog button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonVisualState {
    pub focused: bool,
    pub is_default: bool,
    pub disabled: bool,
}

/// Tri-state checkbox display state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Unchecked,
    Checked,
    Indeterminate,
}

/// Stateless themed chrome painter writing into a [`CellGrid`].
#[derive(Debug, Clone, Copy)]
pub struct ChromePainter<'a> {
    palette: &'a ThemePalette,
}

impl<'a> ChromePainter<'a> {
    #[must_use]
    pub const fn new(palette: &'a ThemePalette) -> Self {
        Self { palette }
    }

    #[must_use]
    pub const fn palette(&self) -> &'a ThemePalette {
        self.palette
    }

    /// Writes either a PUA custom glyph or its standard Unicode fallback depending on `use_pua`.
    #[allow(clippy::too_many_arguments)]
    pub fn put_chrome_glyph(
        &self,
        grid: &mut CellGrid,
        col: u16,
        row: u16,
        glyph: CustomGlyph,
        colors: ColorPair,
        flags: u16,
        use_pua: bool,
    ) {
        let codepoint = if use_pua {
            glyph as u32
        } else {
            CustomGlyph::fallback_char(glyph as u32) as u32
        };
        let flags = if use_pua && self.palette.chrome.style == ChromeStyle::F9 {
            flags | cell_flags::F9_CHROME
        } else {
            flags
        };
        grid.set(
            col,
            row,
            TextCell {
                codepoint,
                fg: colors.fg,
                bg: colors.bg,
                flags,
                grapheme_id: 0,
            },
        );
    }

    /// Draws an outer panel or dialog frame with an optional centered title.
    pub fn draw_outer_box(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        box_colors: ColorPair,
        title_colors: ColorPair,
        title: Option<&str>,
        thin_top: bool,
    ) {
        if rect.width < 2 || rect.height < 2 {
            return;
        }
        let use_pua = self.palette.chrome.procedural_box_drawing;
        let top_flags = if thin_top {
            cell_flags::THIN_TOP_BORDER
        } else {
            0
        };

        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.right() - 1;
        let y1 = rect.bottom() - 1;

        self.put_chrome_glyph(
            grid,
            x0,
            y0,
            CustomGlyph::OuterTopLeft,
            box_colors,
            top_flags,
            use_pua,
        );
        self.put_chrome_glyph(
            grid,
            x1,
            y0,
            CustomGlyph::OuterTopRight,
            box_colors,
            top_flags,
            use_pua,
        );
        self.put_chrome_glyph(
            grid,
            x0,
            y1,
            CustomGlyph::OuterBottomLeft,
            box_colors,
            0,
            use_pua,
        );
        self.put_chrome_glyph(
            grid,
            x1,
            y1,
            CustomGlyph::OuterBottomRight,
            box_colors,
            0,
            use_pua,
        );

        for c in (x0 + 1)..x1 {
            self.put_chrome_glyph(
                grid,
                c,
                y0,
                CustomGlyph::OuterTop,
                box_colors,
                top_flags,
                use_pua,
            );
            self.put_chrome_glyph(
                grid,
                c,
                y1,
                CustomGlyph::OuterBottom,
                box_colors,
                0,
                use_pua,
            );
        }
        for r in (y0 + 1)..y1 {
            self.put_chrome_glyph(grid, x0, r, CustomGlyph::OuterLeft, box_colors, 0, use_pua);
            self.put_chrome_glyph(grid, x1, r, CustomGlyph::OuterRight, box_colors, 0, use_pua);
        }

        if let Some(t) = title.filter(|s| !s.is_empty()) {
            let formatted = format!(" {t} ");
            let max_title_w = rect.width.saturating_sub(4);
            if max_title_w > 0 {
                let title_len = str_display_width(&formatted).min(max_title_w);
                let title_x = x0 + (rect.width.saturating_sub(title_len)) / 2;
                let clip = Rect::new(x0 + 2, y0, max_title_w, 1);
                let end_x = put_str_clipped(
                    grid,
                    clip,
                    title_x,
                    y0,
                    &formatted,
                    title_colors.fg,
                    title_colors.bg,
                    0,
                );
                if self.palette.chrome.style == ChromeStyle::F9 {
                    mark_f9_surface(
                        grid,
                        title_x,
                        end_x,
                        y0,
                        cell_flags::F9_CAPTION,
                        box_colors.bg,
                    );
                }
            }
        }
    }

    /// Draws an inner group box using `U+E020..=U+E025` (or single-line box drawing fallback).
    pub fn draw_inner_box(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        colors: ColorPair,
        title: Option<&str>,
    ) {
        if rect.width < 2 || rect.height < 2 {
            return;
        }
        let use_pua = self.palette.chrome.procedural_box_drawing;
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.right() - 1;
        let y1 = rect.bottom() - 1;

        self.put_chrome_glyph(grid, x0, y0, CustomGlyph::InnerTopLeft, colors, 0, use_pua);
        self.put_chrome_glyph(grid, x1, y0, CustomGlyph::InnerTopRight, colors, 0, use_pua);
        self.put_chrome_glyph(
            grid,
            x0,
            y1,
            CustomGlyph::InnerBottomLeft,
            colors,
            0,
            use_pua,
        );
        self.put_chrome_glyph(
            grid,
            x1,
            y1,
            CustomGlyph::InnerBottomRight,
            colors,
            0,
            use_pua,
        );
        for c in (x0 + 1)..x1 {
            self.put_chrome_glyph(grid, c, y0, CustomGlyph::InnerHoriz, colors, 0, use_pua);
            self.put_chrome_glyph(grid, c, y1, CustomGlyph::InnerHoriz, colors, 0, use_pua);
        }
        for r in (y0 + 1)..y1 {
            self.put_chrome_glyph(grid, x0, r, CustomGlyph::InnerVert, colors, 0, use_pua);
            self.put_chrome_glyph(grid, x1, r, CustomGlyph::InnerVert, colors, 0, use_pua);
        }
        if let Some(t) = title.filter(|s| !s.is_empty()) {
            let formatted = format!(" {t} ");
            let clip = Rect::new(x0 + 2, y0, rect.width.saturating_sub(4), 1);
            let end_x =
                put_str_clipped(grid, clip, x0 + 2, y0, &formatted, colors.fg, colors.bg, 0);
            if self.palette.chrome.style == ChromeStyle::F9 {
                mark_f9_surface(grid, x0 + 2, end_x, y0, cell_flags::F9_CAPTION, colors.bg);
            }
        }
    }

    /// Draws a horizontal separator joining an outer frame (`OuterTeeLeft`..`InnerHoriz`..`OuterTeeRight`).
    pub fn draw_outer_separator(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        row: u16,
        colors: ColorPair,
    ) {
        if rect.width < 2 || row >= grid.rows() {
            return;
        }
        let use_pua = self.palette.chrome.procedural_box_drawing;
        let x0 = rect.x;
        let x1 = rect.right() - 1;
        self.put_chrome_glyph(grid, x0, row, CustomGlyph::OuterTeeLeft, colors, 0, use_pua);
        self.put_chrome_glyph(
            grid,
            x1,
            row,
            CustomGlyph::OuterTeeRight,
            colors,
            0,
            use_pua,
        );
        for c in (x0 + 1)..x1 {
            self.put_chrome_glyph(grid, c, row, CustomGlyph::InnerHoriz, colors, 0, use_pua);
        }
    }

    /// Draws a subtle darkened window drop shadow to the right (+2 cols) and bottom (+1 row) of `rect`.
    pub fn draw_drop_shadow(&self, grid: &mut CellGrid, rect: Rect) {
        if self.palette.chrome.style == ChromeStyle::F9 {
            return;
        }
        let cols = grid.cols();
        let rows = grid.rows();
        let darken = |c: RgbColor| RgbColor::rgb(c.r / 3, c.g / 3, c.b / 3);
        let apply = |grid: &mut CellGrid, col: u16, row: u16| {
            if col >= cols || row >= rows {
                return;
            }
            let idx = usize::from(row) * usize::from(cols) + usize::from(col);
            let mut cell = grid.cells()[idx];
            cell.fg = darken(cell.fg);
            cell.bg = darken(cell.bg);
            grid.set(col, row, cell);
        };

        for r in (rect.y + 1)..=rect.bottom() {
            apply(grid, rect.right(), r);
            apply(grid, rect.right().saturating_add(1), r);
        }
        for c in (rect.x + 2)..rect.right() {
            apply(grid, c, rect.bottom());
        }
    }

    /// Draws a vertical scrollbar at column `col`, rows `y..y+height`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_vscrollbar(
        &self,
        grid: &mut CellGrid,
        col: u16,
        y: u16,
        height: u16,
        position: usize,
        total: usize,
        colors: ColorPair,
    ) {
        if height < 3 || col >= grid.cols() {
            return;
        }
        let use_pua = self.palette.chrome.graphical_scrollbars;
        self.put_chrome_glyph(grid, col, y, CustomGlyph::ScrollArrowUp, colors, 0, use_pua);
        self.put_chrome_glyph(
            grid,
            col,
            y + height - 1,
            CustomGlyph::ScrollArrowDown,
            colors,
            0,
            use_pua,
        );

        let track_len = usize::from(height - 2);
        let thumb_offset = if total <= 1 || track_len <= 1 {
            0
        } else {
            let clamped = position.min(total - 1);
            (clamped * (track_len - 1)) / (total - 1)
        };

        for i in 0..track_len {
            let r = y + 1 + u16::try_from(i).unwrap_or(0);
            let glyph = if i == thumb_offset {
                CustomGlyph::ScrollThumbVert
            } else {
                CustomGlyph::ScrollTrackVert
            };
            self.put_chrome_glyph(grid, col, r, glyph, colors, 0, use_pua);
        }
    }

    /// Draws a button with optional default `{ }` markers, `&` hotkey highlight, and NU8 3D shadow.
    /// Returns the visual width of the button label (excluding trailing shadow cell).
    pub fn draw_button(
        &self,
        grid: &mut CellGrid,
        x: u16,
        y: u16,
        label: &str,
        state: ButtonVisualState,
        backdrop_bg: RgbColor,
    ) -> u16 {
        let (colors, hi_colors) = if state.disabled {
            (self.palette.dialog_disabled, self.palette.dialog_disabled)
        } else if state.focused {
            if state.is_default {
                (
                    self.palette.dialog_default_button_selected,
                    self.palette.dialog_default_button_highlight_selected,
                )
            } else {
                (
                    self.palette.dialog_button_selected,
                    self.palette.dialog_button_highlight_selected,
                )
            }
        } else if state.is_default {
            (
                self.palette.dialog_default_button,
                self.palette.dialog_default_button_highlight,
            )
        } else {
            (
                self.palette.dialog_button,
                self.palette.dialog_button_highlight,
            )
        };

        let modern = self.palette.chrome.style == ChromeStyle::F9;
        let formatted = if modern {
            format!("   {label}   ")
        } else if state.is_default {
            format!(" {{ {label} }} ")
        } else {
            format!(" [ {label} ] ")
        };
        let bounds = Rect::new(0, 0, grid.cols(), grid.rows());
        let end_x = draw_hotkey_text(grid, bounds, x, y, &formatted, colors, hi_colors);
        let width = end_x.saturating_sub(x);

        if modern {
            let mut flags = cell_flags::F9_BUTTON;
            if state.focused {
                flags |= cell_flags::F9_FOCUSED;
            }
            mark_f9_surface(grid, x, end_x, y, flags, backdrop_bg);
            return width;
        }

        if self.palette.chrome.button_shadows && width > 0 {
            let shadow_pair = ColorPair::new(RgbColor::rgb(0, 0, 0), backdrop_bg);
            self.put_chrome_glyph(
                grid,
                end_x,
                y,
                CustomGlyph::ButtonShadowRight,
                shadow_pair,
                0,
                true,
            );
            for c in (x + 1)..end_x {
                self.put_chrome_glyph(
                    grid,
                    c,
                    y + 1,
                    CustomGlyph::ButtonShadowBottom,
                    shadow_pair,
                    0,
                    true,
                );
            }
            self.put_chrome_glyph(
                grid,
                end_x,
                y + 1,
                CustomGlyph::ButtonShadowCorner,
                shadow_pair,
                0,
                true,
            );
        }
        width
    }

    /// Draws a checkbox (`U+E040`/`U+E041`/`U+E042` or `[ ]`/`[x]`/`[?]`) followed by its label.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_checkbox(
        &self,
        grid: &mut CellGrid,
        clip: Rect,
        x: u16,
        y: u16,
        state: CheckState,
        label: &str,
        focused: bool,
        disabled: bool,
    ) {
        let colors = if disabled {
            self.palette.dialog_disabled
        } else if focused {
            self.palette.dialog_list_selected
        } else {
            self.palette.dialog_text
        };
        let hi_colors = if disabled {
            self.palette.dialog_disabled
        } else if focused {
            self.palette.dialog_button_highlight_selected
        } else {
            self.palette.dialog_text_highlight
        };

        let label_x = if self.palette.chrome.graphical_controls {
            let glyph = match state {
                CheckState::Unchecked => CustomGlyph::CheckboxUnchecked,
                CheckState::Checked => CustomGlyph::CheckboxChecked,
                CheckState::Indeterminate => CustomGlyph::CheckboxIndeterminate,
            };
            self.put_chrome_glyph(grid, x, y, glyph, colors, 0, true);
            x + 2
        } else {
            let box_str = match state {
                CheckState::Unchecked => "[ ] ",
                CheckState::Checked => "[x] ",
                CheckState::Indeterminate => "[?] ",
            };
            put_str_clipped(grid, clip, x, y, box_str, colors.fg, colors.bg, 0)
        };

        draw_hotkey_text(grid, clip, label_x, y, label, colors, hi_colors);
    }

    /// Draws a radio option (`U+E043`/`U+E044` or `( )`/`(•)`) followed by its label.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_radio(
        &self,
        grid: &mut CellGrid,
        clip: Rect,
        x: u16,
        y: u16,
        selected: bool,
        label: &str,
        focused: bool,
        disabled: bool,
    ) {
        let colors = if disabled {
            self.palette.dialog_disabled
        } else if focused {
            self.palette.dialog_list_selected
        } else {
            self.palette.dialog_text
        };
        let hi_colors = if disabled {
            self.palette.dialog_disabled
        } else if focused {
            self.palette.dialog_button_highlight_selected
        } else {
            self.palette.dialog_text_highlight
        };

        let label_x = if self.palette.chrome.graphical_controls {
            let glyph = if selected {
                CustomGlyph::RadioChecked
            } else {
                CustomGlyph::RadioUnchecked
            };
            self.put_chrome_glyph(grid, x, y, glyph, colors, 0, true);
            x + 2
        } else {
            let marker = if selected { "(•) " } else { "( ) " };
            put_str_clipped(grid, clip, x, y, marker, colors.fg, colors.bg, 0)
        };

        draw_hotkey_text(grid, clip, label_x, y, label, colors, hi_colors);
    }

    /// Draws a horizontal progress bar of `width` cells (`fraction` in `0.0..=1.0`).
    pub fn draw_progress_bar(
        &self,
        grid: &mut CellGrid,
        x: u16,
        y: u16,
        width: u16,
        fraction: f32,
        colors: ColorPair,
    ) {
        if width == 0 || y >= grid.rows() {
            return;
        }
        let clamped = fraction.clamp(0.0, 1.0);
        let filled = ((f32::from(width) * clamped).round() as u16).min(width);
        let clip = Rect::new(x, y, width, 1);
        for offset in 0..width {
            let ch = if offset < filled { '█' } else { '░' };
            let mut buf = [0_u8; 4];
            let s = ch.encode_utf8(&mut buf);
            put_str_clipped(grid, clip, x + offset, y, s, colors.fg, colors.bg, 0);
        }
    }

    /// Draws the bottom function keybar with one slot per key from F1 through F12.
    pub fn draw_keybar(&self, grid: &mut CellGrid, row: u16, labels: [&str; FUNCTION_KEYS]) {
        let cols = grid.cols();
        let min_width = cols / FUNCTION_KEYS as u16;
        if row >= grid.rows() || min_width < 2 {
            return;
        }
        let modern = self.palette.chrome.style == ChromeStyle::F9 && min_width >= 5;
        let bar_bg = if modern {
            self.palette.keybar_num.bg
        } else {
            self.palette.keybar_text.bg
        };
        fill_rect(
            grid,
            Rect::new(0, row, cols, 1),
            ' ',
            self.palette.keybar_text.fg,
            bar_bg,
            0,
        );
        for (idx, label) in labels.iter().enumerate() {
            let (slot_x, slot_w) = keybar_slot(cols, idx);
            let num = format!("{}", idx + 1);
            let num_len = u16::try_from(num.len()).unwrap_or(1);
            let clip = Rect::new(slot_x, row, slot_w, 1);
            if modern {
                fill_rect(
                    grid,
                    clip,
                    ' ',
                    self.palette.keybar_text.fg,
                    self.palette.keybar_text.bg,
                    0,
                );
                let combined = if !label.is_empty()
                    && usize::from(num_len) + 1 + usize::from(str_display_width(label))
                        < usize::from(slot_w)
                {
                    format!("{num} {label}")
                } else {
                    format!("{num}{label}")
                };
                put_str_clipped(
                    grid,
                    clip,
                    slot_x + 1,
                    row,
                    &combined,
                    self.palette.keybar_text.fg,
                    self.palette.keybar_text.bg,
                    0,
                );
                mark_f9_surface(
                    grid,
                    slot_x,
                    slot_x + slot_w,
                    row,
                    cell_flags::F9_BUTTON,
                    self.palette.keybar_num.bg,
                );
            } else {
                put_str_clipped(
                    grid,
                    clip,
                    slot_x,
                    row,
                    &num,
                    self.palette.keybar_num.fg,
                    self.palette.keybar_num.bg,
                    0,
                );
                put_str_clipped(
                    grid,
                    clip,
                    slot_x + num_len,
                    row,
                    label,
                    self.palette.keybar_text.fg,
                    self.palette.keybar_text.bg,
                    0,
                );
            }
        }
    }
}

// The first cell carries the backdrop color. The remaining cells keep the
// surface fill and each character's normal or accelerator foreground.
fn mark_f9_surface(
    grid: &mut CellGrid,
    start: u16,
    end: u16,
    row: u16,
    flags: u16,
    backdrop: RgbColor,
) {
    let end = end.min(grid.cols());
    if row >= grid.rows() || end.saturating_sub(start) < 2 {
        return;
    }
    let row_start = usize::from(row) * usize::from(grid.cols());
    for col in start..end {
        let mut cell = grid.cells()[row_start + usize::from(col)];
        cell.flags |= flags;
        if col == start {
            cell.flags |= cell_flags::F9_SURFACE_START;
            cell.bg = backdrop;
        }
        grid.set(col, row, cell);
    }
}

/// Parses an ampersand hotkey label (e.g. `"&Files"`) and returns the first hotkey character.
#[must_use]
pub fn extract_hotkey(label: &str) -> Option<char> {
    let mut chars = label.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            if let Some(&next) = chars.peek() {
                if next == '&' {
                    let _ = chars.next();
                } else {
                    return Some(next.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// Draws text with `&`-prefixed hotkey characters rendered in `highlight` color.
/// Returns the ending column after the last character.
pub fn draw_hotkey_text(
    grid: &mut CellGrid,
    clip: Rect,
    x: u16,
    y: u16,
    text: &str,
    normal: ColorPair,
    highlight: ColorPair,
) -> u16 {
    let mut col = x;
    let mut chars = text.chars().peekable();
    let mut next_is_hotkey = false;
    while let Some(ch) = chars.next() {
        if ch == '&' && !next_is_hotkey {
            if chars.peek() == Some(&'&') {
                let _ = chars.next();
                col = put_str_clipped(grid, clip, col, y, "&", normal.fg, normal.bg, 0);
            } else {
                next_is_hotkey = true;
            }
            continue;
        }
        let pair = if next_is_hotkey {
            next_is_hotkey = false;
            highlight
        } else {
            normal
        };
        let mut buf = [0_u8; 4];
        let s = ch.encode_utf8(&mut buf);
        col = put_str_clipped(grid, clip, col, y, s, pair.fg, pair.bg, 0);
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::extract_plain_text;

    #[test]
    fn nu8_and_f9_classic_chrome_render_expected_pua_and_flags() {
        let nu8 = ThemePalette::nu8_default();
        let classic = ThemePalette::classic_default();
        assert_eq!(nu8.chrome.style, ChromeStyle::Nu8);
        assert!(!nu8.chrome.thin_panel_top);
        assert_eq!(classic.chrome.style, ChromeStyle::F9);
        assert!(!classic.chrome.thin_panel_top);
        assert!(!classic.chrome.button_shadows);

        let mut grid = CellGrid::new(30, 8);
        let painter = ChromePainter::new(&classic);
        painter.draw_outer_box(
            &mut grid,
            Rect::new(0, 0, 20, 6),
            classic.panel_box,
            classic.panel_title_selected,
            Some("Left"),
            classic.chrome.thin_panel_top,
        );
        assert_eq!(grid.cells()[0].codepoint, CustomGlyph::OuterTopLeft as u32);
        assert_ne!(grid.cells()[0].flags & cell_flags::F9_CHROME, 0);
        assert_eq!(grid.cells()[0].flags & cell_flags::THIN_TOP_BORDER, 0);
        assert_eq!(extract_hotkey("&Copy"), Some('c'));

        // Panel caption carries F9_CAPTION + F9_SURFACE_START with panel backdrop color on start cell
        let caption_start = (0..20)
            .find(|&c| (grid.cells()[c].flags & cell_flags::F9_CAPTION) != 0)
            .expect("F9 caption cells present");
        assert_ne!(
            grid.cells()[caption_start].flags & cell_flags::F9_SURFACE_START,
            0
        );
        assert_eq!(grid.cells()[caption_start].bg, classic.panel_box.bg);
        assert_eq!(
            grid.cells()[caption_start + 1].bg,
            classic.panel_title_selected.bg
        );

        let plain = extract_plain_text(&grid, Rect::new(0, 0, 20, 1));
        assert!(plain.contains("Left"));
        assert!(plain.starts_with('╔'));

        // Keybar pills in F9 chrome carry keybar_num.bg backdrop on start cell and keybar_text.bg inside
        let mut kb = CellGrid::new(100, 1);
        painter.draw_keybar(
            &mut kb,
            0,
            [
                "Help", "Menu", "View", "Edit", "Copy", "RenMov", "Mkdir", "Delete", "Menu",
                "Quit", "", "Screen",
            ],
        );
        assert_ne!(kb.cells()[0].flags & cell_flags::F9_BUTTON, 0);
        assert_ne!(kb.cells()[0].flags & cell_flags::F9_SURFACE_START, 0);
        assert_eq!(kb.cells()[0].bg, classic.keybar_num.bg);
        assert_eq!(kb.cells()[1].bg, classic.keybar_text.bg);
    }

    #[test]
    fn f9_button_marks_surface_and_focus_without_legacy_shadows() {
        let classic = ThemePalette::classic_default();
        let mut grid = CellGrid::new(30, 5);
        let painter = ChromePainter::new(&classic);
        let width = painter.draw_button(
            &mut grid,
            2,
            1,
            "&OK",
            ButtonVisualState {
                focused: true,
                is_default: true,
                disabled: false,
            },
            classic.dialog_box.bg,
        );
        assert!(width >= 8);
        let row_start = usize::from(grid.cols());
        assert_ne!(grid.cells()[row_start + 2].flags & cell_flags::F9_BUTTON, 0);
        assert_ne!(
            grid.cells()[row_start + 2].flags & cell_flags::F9_SURFACE_START,
            0
        );
        assert_ne!(
            grid.cells()[row_start + 2].flags & cell_flags::F9_FOCUSED,
            0
        );
        assert_eq!(grid.cells()[row_start + 2].bg, classic.dialog_box.bg);
        assert_eq!(
            grid.cells()[row_start + 3].bg,
            classic.dialog_button_selected.bg
        );
        let after_idx = row_start + usize::from(2 + width);
        assert_ne!(
            grid.cells()[after_idx].codepoint,
            CustomGlyph::ButtonShadowRight as u32
        );
    }

    #[test]
    fn button_renders_3d_shadow_when_enabled() {
        let nu8 = ThemePalette::nu8_default();
        let mut grid = CellGrid::new(30, 5);
        let painter = ChromePainter::new(&nu8);
        let width = painter.draw_button(
            &mut grid,
            2,
            1,
            "&OK",
            ButtonVisualState {
                focused: true,
                is_default: true,
                disabled: false,
            },
            nu8.dialog_box.bg,
        );
        assert!(width > 4);
        let shadow_idx = usize::from(grid.cols()) + usize::from(2 + width);
        assert_eq!(
            grid.cells()[shadow_idx].codepoint,
            CustomGlyph::ButtonShadowRight as u32
        );
    }
}

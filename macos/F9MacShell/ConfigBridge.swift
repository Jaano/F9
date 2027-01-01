import AppKit
import Combine
import Foundation
import SwiftUI

// MARK: - Typed Rust DTO Mirrors (1:1 with `f9-contracts` & `f9-ffi::config_bridge`)

public struct SystemSettingsDTO: Codable, Equatable {
    public var sudo_enabled: Bool
    public var sudo_password_expiration_secs: UInt32
    public var sudo_confirm_modify: Bool
    public var delete_to_trash: Bool
    public var find_use_spotlight: Bool
    public var save_history: Bool
    public var history_limit: Int
    public var auto_save_setup: Bool
}

public struct PanelSettingsDTO: Codable, Equatable {
    public var parent_at_root_opens_location: Bool
    public var tree_auto_change_folder: Bool
    public var show_hidden: Bool
    public var highlight_files: Bool
    public var select_folders: Bool
    public var auto_update_enabled: Bool
    public var auto_update_limit: Int
    public var show_column_titles: Bool
    public var show_panel_status: Bool
    public var show_panel_totals: Bool
    public var show_free_space: Bool
    public var show_panel_scrollbar: Bool
    public var show_sort_mode: Bool
}

public enum InputCursorShapeDTO: String, Codable, CaseIterable {
    case underline
    case block
}

/// When a chosen theme is used; `always` counts while the theme does not follow macOS.
public enum ThemeSlotDTO: String, Codable, Equatable {
    case always
    case light
    case dark

    var code: UInt32 {
        switch self {
        case .always: return F9_THEME_SLOT_ALWAYS
        case .light: return F9_THEME_SLOT_LIGHT
        case .dark: return F9_THEME_SLOT_DARK
        }
    }
}

public struct InterfaceSettingsDTO: Codable, Equatable {
    public var theme: String
    public var theme_follows_system: Bool
    public var light_theme: String
    public var dark_theme: String
    public var show_key_bar: Bool
    public var show_menu_bar: Bool
    public var panel_console_lines: UInt8
    public var blink_input_cursor: Bool
    public var input_cursor_shape: InputCursorShapeDTO
    public var console_font_name: String?
    public var console_font_size: UInt16?
    public var mouse_enabled: Bool

    subscript(themeFor slot: ThemeSlotDTO) -> String {
        get {
            switch slot {
            case .always: return theme
            case .light: return light_theme
            case .dark: return dark_theme
            }
        }
        set {
            switch slot {
            case .always: theme = newValue
            case .light: light_theme = newValue
            case .dark: dark_theme = newValue
            }
        }
    }

    /// Takes over the theme choice and the console font of `other`.
    mutating func copyAppearance(from other: InterfaceSettingsDTO) {
        theme = other.theme
        theme_follows_system = other.theme_follows_system
        light_theme = other.light_theme
        dark_theme = other.dark_theme
        console_font_name = other.console_font_name
        console_font_size = other.console_font_size
    }
}

public struct EditorSettingsDTO: Codable, Equatable {
    public var tab_size: UInt8
    public var expand_tabs: Bool
    public var auto_indent: Bool
    public var syntax_highlighting: Bool
    public var git_gutter: Bool
    public var line_numbers: Bool
    public var scrollbar: Bool
}

public struct ViewerSettingsDTO: Codable, Equatable {
    public var line_numbers: Bool
    public var scrollbar: Bool
}

public struct TerminalSettingsDTO: Codable, Equatable {
    public var shell_path: String
    public var shell_args: [String]
    public var command_separator: Bool
    public var prompt_format: String
    public var scrollback_lines: Int
    public var confirm_multiline_paste: Bool
    public var bracketed_paste: Bool
    public var alt_as_meta: Bool
}

public struct AppSettingsDTO: Codable, Equatable {
    public var schema: UInt32
    public var system: SystemSettingsDTO
    public var panels: PanelSettingsDTO
    public var interface: InterfaceSettingsDTO
    public var editor: EditorSettingsDTO
    public var viewer: ViewerSettingsDTO
    public var terminal: TerminalSettingsDTO
}

public enum NetFsProtocolDTO: String, Codable, CaseIterable, Identifiable {
    case sftp
    case ftp
    case ftps
    case webdav
    case webdavs
    case adb
    case file

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .sftp: return "SFTP / SSH"
        case .ftp: return "FTP"
        case .ftps: return "FTPS (TLS)"
        case .webdav: return "WebDAV"
        case .webdavs: return "WebDAVs (TLS)"
        case .adb: return "Android ADB"
        case .file: return "Local File URL"
        }
    }
}

public struct NetFsSiteDTO: Codable, Equatable, Identifiable {
    public var id: String { "\(name)::\(host)::\(remote_path)" }
    public var name: String
    public var protocolKind: NetFsProtocolDTO
    public var host: String
    public var port: UInt16?
    public var username: String?
    public var remote_path: String
    public var pinned: Bool
    public var keychain_account: String?

    enum CodingKeys: String, CodingKey {
        case name
        case protocolKind = "protocol"
        case host
        case port
        case username
        case remote_path
        case pinned
        case keychain_account
    }
}

public struct SitesFileDTO: Codable, Equatable {
    public var schema: UInt32
    public var sites: [NetFsSiteDTO]
}

public struct FileAssociationDTO: Codable, Equatable {
    public var description: String
    public var mask: String
    public var execute: String?
    public var view: String?
    public var edit: String?
    public var alternate_view: String? = nil
    public var alternate_edit: String? = nil
}

public struct AssociationsFileDTO: Codable, Equatable {
    public var schema: UInt32
    public var rules: [FileAssociationDTO]
}

public struct UserMenuItemDTO: Codable, Equatable {
    public var label: String
    public var hotkey: String?
    public var command: String?
    public var f9_command: String?
    public var children: [UserMenuItemDTO]
}

public struct UserMenuFileDTO: Codable, Equatable {
    public var schema: UInt32
    public var items: [UserMenuItemDTO]
}

public enum ChromeStyleDTO: String, Codable, CaseIterable, Identifiable {
    case classic
    case nu8
    case f9
    case custom

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .classic: return "Classic"
        case .nu8: return "NU8"
        case .f9: return "F9"
        case .custom: return "Custom"
        }
    }
}

public struct GlyphSpecDTO: Codable, Equatable {
    public var mode: String
    public var file: String?
}

public struct ThemeFontSpecDTO: Codable, Equatable {
    public var family: String?
    public var bundled: String?
    public var size: UInt16?
    public var allow_user_override: Bool
}

public struct ThemeChromeSpecDTO: Codable, Equatable {
    public var style: ChromeStyleDTO
    public var procedural_box_drawing: Bool
    public var button_shadows: Bool
    public var graphical_controls: Bool
    public var graphical_scrollbars: Bool
    public var thin_panel_top: Bool
    public var pixel_art_scaling: Bool
}

public struct ThemeColorPairDTO: Codable, Equatable {
    public var fg: String
    public var bg: String
}

public struct HighlightSlotStyleDTO: Codable, Equatable {
    public var bold: Bool
    public var underline: Bool
    public var strikeout: Bool
    public var inverse: Bool

    public init(bold: Bool = false, underline: Bool = false, strikeout: Bool = false, inverse: Bool = false) {
        self.bold = bold
        self.underline = underline
        self.strikeout = strikeout
        self.inverse = inverse
    }

    public var isEmpty: Bool {
        !bold && !underline && !strikeout && !inverse
    }
}

public enum HighlightRuleState: Int, CaseIterable, Identifiable {
    case normal = 0
    case selected = 1
    case cursor = 2
    case selectedCursor = 3

    public var id: Int { rawValue }

    public var label: String {
        switch self {
        case .normal: return "Normal"
        case .selected: return "Selected"
        case .cursor: return "Cursor"
        case .selectedCursor: return "Sel+Cur"
        }
    }
}

public enum HighlightRuleTarget: Int, CaseIterable, Identifiable {
    case file = 0
    case mark = 1

    public var id: Int { rawValue }

    public var label: String {
        switch self {
        case .file: return "Filename"
        case .mark: return "Mark"
        }
    }
}

public struct HighlightRuleDTO: Codable, Equatable {
    public var name: String
    public var enabled: Bool
    public var mask: String
    public var ignore_mask: Bool
    public var mask_ignore_case: Bool
    public var continue_processing: Bool
    public var use_size: Bool
    public var size_above: String
    public var size_below: String
    public var include_attributes: UInt32
    public var exclude_attributes: UInt32
    public var mark: String
    public var indent: UInt8
    public var mark_inherit: Bool
    public var mark_add: Bool
    public var normal_fg: String?
    public var normal_bg: String?
    public var selected_fg: String?
    public var selected_bg: String?
    public var cursor_fg: String?
    public var cursor_bg: String?
    public var selected_cursor_fg: String?
    public var selected_cursor_bg: String?
    public var mark_normal_fg: String?
    public var mark_normal_bg: String?
    public var mark_selected_fg: String?
    public var mark_selected_bg: String?
    public var mark_cursor_fg: String?
    public var mark_cursor_bg: String?
    public var mark_selected_cursor_fg: String?
    public var mark_selected_cursor_bg: String?
    public var normal_style: HighlightSlotStyleDTO?
    public var selected_style: HighlightSlotStyleDTO?
    public var cursor_style: HighlightSlotStyleDTO?
    public var selected_cursor_style: HighlightSlotStyleDTO?
    public var mark_normal_style: HighlightSlotStyleDTO?
    public var mark_selected_style: HighlightSlotStyleDTO?
    public var mark_cursor_style: HighlightSlotStyleDTO?
    public var mark_selected_cursor_style: HighlightSlotStyleDTO?

    public init(
        name: String = "New Rule",
        enabled: Bool = true,
        mask: String = "*",
        ignore_mask: Bool = false,
        mask_ignore_case: Bool = true,
        continue_processing: Bool = false,
        use_size: Bool = false,
        size_above: String = "",
        size_below: String = "",
        include_attributes: UInt32 = 0,
        exclude_attributes: UInt32 = 0,
        mark: String = "",
        indent: UInt8 = 0,
        mark_inherit: Bool = true,
        mark_add: Bool = false,
        normal_fg: String? = nil,
        normal_bg: String? = nil,
        selected_fg: String? = nil,
        selected_bg: String? = nil,
        cursor_fg: String? = nil,
        cursor_bg: String? = nil,
        selected_cursor_fg: String? = nil,
        selected_cursor_bg: String? = nil,
        mark_normal_fg: String? = nil,
        mark_normal_bg: String? = nil,
        mark_selected_fg: String? = nil,
        mark_selected_bg: String? = nil,
        mark_cursor_fg: String? = nil,
        mark_cursor_bg: String? = nil,
        mark_selected_cursor_fg: String? = nil,
        mark_selected_cursor_bg: String? = nil,
        normal_style: HighlightSlotStyleDTO? = nil,
        selected_style: HighlightSlotStyleDTO? = nil,
        cursor_style: HighlightSlotStyleDTO? = nil,
        selected_cursor_style: HighlightSlotStyleDTO? = nil,
        mark_normal_style: HighlightSlotStyleDTO? = nil,
        mark_selected_style: HighlightSlotStyleDTO? = nil,
        mark_cursor_style: HighlightSlotStyleDTO? = nil,
        mark_selected_cursor_style: HighlightSlotStyleDTO? = nil
    ) {
        self.name = name
        self.enabled = enabled
        self.mask = mask
        self.ignore_mask = ignore_mask
        self.mask_ignore_case = mask_ignore_case
        self.continue_processing = continue_processing
        self.use_size = use_size
        self.size_above = size_above
        self.size_below = size_below
        self.include_attributes = include_attributes
        self.exclude_attributes = exclude_attributes
        self.mark = mark
        self.indent = indent
        self.mark_inherit = mark_inherit
        self.mark_add = mark_add
        self.normal_fg = normal_fg
        self.normal_bg = normal_bg
        self.selected_fg = selected_fg
        self.selected_bg = selected_bg
        self.cursor_fg = cursor_fg
        self.cursor_bg = cursor_bg
        self.selected_cursor_fg = selected_cursor_fg
        self.selected_cursor_bg = selected_cursor_bg
        self.mark_normal_fg = mark_normal_fg
        self.mark_normal_bg = mark_normal_bg
        self.mark_selected_fg = mark_selected_fg
        self.mark_selected_bg = mark_selected_bg
        self.mark_cursor_fg = mark_cursor_fg
        self.mark_cursor_bg = mark_cursor_bg
        self.mark_selected_cursor_fg = mark_selected_cursor_fg
        self.mark_selected_cursor_bg = mark_selected_cursor_bg
        self.normal_style = normal_style
        self.selected_style = selected_style
        self.cursor_style = cursor_style
        self.selected_cursor_style = selected_cursor_style
        self.mark_normal_style = mark_normal_style
        self.mark_selected_style = mark_selected_style
        self.mark_cursor_style = mark_cursor_style
        self.mark_selected_cursor_style = mark_selected_cursor_style
    }

    public var isDefaultRule: Bool {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
            .caseInsensitiveCompare("Default") == .orderedSame
    }

    public func fgHex(target: HighlightRuleTarget, state: HighlightRuleState) -> String? {
        switch (target, state) {
        case (.file, .normal): return normal_fg
        case (.file, .selected): return selected_fg
        case (.file, .cursor): return cursor_fg
        case (.file, .selectedCursor): return selected_cursor_fg
        case (.mark, .normal): return mark_normal_fg
        case (.mark, .selected): return mark_selected_fg
        case (.mark, .cursor): return mark_cursor_fg
        case (.mark, .selectedCursor): return mark_selected_cursor_fg
        }
    }

    public mutating func setFgHex(_ hex: String?, target: HighlightRuleTarget, state: HighlightRuleState) {
        switch (target, state) {
        case (.file, .normal): normal_fg = hex
        case (.file, .selected): selected_fg = hex
        case (.file, .cursor): cursor_fg = hex
        case (.file, .selectedCursor): selected_cursor_fg = hex
        case (.mark, .normal): mark_normal_fg = hex
        case (.mark, .selected): mark_selected_fg = hex
        case (.mark, .cursor): mark_cursor_fg = hex
        case (.mark, .selectedCursor): mark_selected_cursor_fg = hex
        }
    }

    public func bgHex(target: HighlightRuleTarget, state: HighlightRuleState) -> String? {
        switch (target, state) {
        case (.file, .normal): return normal_bg
        case (.file, .selected): return selected_bg
        case (.file, .cursor): return cursor_bg
        case (.file, .selectedCursor): return selected_cursor_bg
        case (.mark, .normal): return mark_normal_bg
        case (.mark, .selected): return mark_selected_bg
        case (.mark, .cursor): return mark_cursor_bg
        case (.mark, .selectedCursor): return mark_selected_cursor_bg
        }
    }

    public mutating func setBgHex(_ hex: String?, target: HighlightRuleTarget, state: HighlightRuleState) {
        switch (target, state) {
        case (.file, .normal): normal_bg = hex
        case (.file, .selected): selected_bg = hex
        case (.file, .cursor): cursor_bg = hex
        case (.file, .selectedCursor): selected_cursor_bg = hex
        case (.mark, .normal): mark_normal_bg = hex
        case (.mark, .selected): mark_selected_bg = hex
        case (.mark, .cursor): mark_cursor_bg = hex
        case (.mark, .selectedCursor): mark_selected_cursor_bg = hex
        }
    }

    public func slotStyle(target: HighlightRuleTarget, state: HighlightRuleState) -> HighlightSlotStyleDTO {
        let opt: HighlightSlotStyleDTO?
        switch (target, state) {
        case (.file, .normal): opt = normal_style
        case (.file, .selected): opt = selected_style
        case (.file, .cursor): opt = cursor_style
        case (.file, .selectedCursor): opt = selected_cursor_style
        case (.mark, .normal): opt = mark_normal_style
        case (.mark, .selected): opt = mark_selected_style
        case (.mark, .cursor): opt = mark_cursor_style
        case (.mark, .selectedCursor): opt = mark_selected_cursor_style
        }
        return opt ?? HighlightSlotStyleDTO()
    }

    public mutating func setSlotStyle(_ style: HighlightSlotStyleDTO, target: HighlightRuleTarget, state: HighlightRuleState) {
        let stored: HighlightSlotStyleDTO? = style.isEmpty ? nil : style
        switch (target, state) {
        case (.file, .normal): normal_style = stored
        case (.file, .selected): selected_style = stored
        case (.file, .cursor): cursor_style = stored
        case (.file, .selectedCursor): selected_cursor_style = stored
        case (.mark, .normal): mark_normal_style = stored
        case (.mark, .selected): mark_selected_style = stored
        case (.mark, .cursor): mark_cursor_style = stored
        case (.mark, .selectedCursor): mark_selected_cursor_style = stored
        }
    }
}

public struct ThemeManifestDTO: Codable, Equatable {
    public var schema: UInt32
    public var name: String
    public var author: String
    public var font: ThemeFontSpecDTO
    public var chrome: ThemeChromeSpecDTO
    public var glyphs: [String: GlyphSpecDTO]
}

public struct ThemeColorsFileDTO: Codable, Equatable {
    public var ui: [String: ThemeColorPairDTO]
    public var syntax: [String: ThemeColorPairDTO]
}

public struct ThemeHighlightFileDTO: Codable, Equatable {
    public var rules: [HighlightRuleDTO]
}

public struct ThemeSpecDTO: Codable, Equatable {
    public var manifest: ThemeManifestDTO
    public var colors: ThemeColorsFileDTO
    public var highlights: ThemeHighlightFileDTO
}

/// A theme loaded for editing; `source_name` is the preset it started from.
public struct ThemeDraftDTO: Codable, Equatable {
    public var theme: ThemeSpecDTO
    public var source_name: String
}

public struct ThemeSummaryDTO: Codable, Equatable, Identifiable {
    public var id: String { name }
    public var name: String
    public var author: String
    public var style: ChromeStyleDTO
    public var is_user_theme: Bool
}

public struct ModuleSummaryDTO: Codable, Equatable, Identifiable {
    public var id: String
    public var `class`: String
}

public struct AboutInfoDTO: Codable, Equatable {
    public var version: String
    public var architecture: String
    public var profile_config_dir: String
    public var profile_cache_dir: String
    public var active_theme: String
    public var theme_count: Int
    public var modules: [ModuleSummaryDTO]
}

public struct ConfigSnapshotDTO: Codable, Equatable {
    public var settings: AppSettingsDTO
    public var sites: SitesFileDTO
    public var associations: AssociationsFileDTO
    public var user_menu: UserMenuFileDTO
    public var themes: [ThemeSummaryDTO]
    public var active_theme: ThemeSpecDTO
    public var theme_source: String
    public var theme_slot: ThemeSlotDTO
    public var about: AboutInfoDTO
}

// MARK: - Hex <-> SwiftUI Color Conversion Helpers

public extension Color {
    init(f9Hex hex: String) {
        let cleaned = hex.trimmingCharacters(in: CharacterSet(charactersIn: "# "))
        var rgb: UInt64 = 0
        if cleaned.count == 6, Scanner(string: cleaned).scanHexInt64(&rgb) {
            let r = Double((rgb >> 16) & 0xFF) / 255.0
            let g = Double((rgb >> 8) & 0xFF) / 255.0
            let b = Double(rgb & 0xFF) / 255.0
            self.init(.sRGB, red: r, green: g, blue: b, opacity: 1.0)
        } else {
            self.init(.sRGB, red: 0.0, green: 0.0, blue: 0.0, opacity: 1.0)
        }
    }

    func toF9Hex() -> String {
        let nsColor = NSColor(self).usingColorSpace(.sRGB) ?? NSColor.black
        let r = Int(round(max(0, min(1, nsColor.redComponent)) * 255.0))
        let g = Int(round(max(0, min(1, nsColor.greenComponent)) * 255.0))
        let b = Int(round(max(0, min(1, nsColor.blueComponent)) * 255.0))
        return String(format: "#%02X%02X%02X", r, g, b)
    }
}

extension NSApplication {
    var isDarkAppearance: Bool {
        effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
    }
}

// MARK: - Thin Observable FFI Bridge (Zero Business Logic in Swift)

public final class F9ConfigBridge: ObservableObject {
    public private(set) var runtime: OpaquePointer?
    public weak var consoleView: F9ConsoleView?

    @Published public var snapshot: ConfigSnapshotDTO?
    @Published public var statusMessage: String = ""

    private var savedFontName: String?
    private var savedFontSize: CGFloat?
    /// The saved font belongs to the theme of the other macOS appearance.
    private var savedFontIsStale = false
    private var appearanceObservation: NSKeyValueObservation?
    private var includeThemeCatalog = false

    public init(runtime: OpaquePointer, consoleView: F9ConsoleView?) {
        self.runtime = runtime
        self.consoleView = consoleView
    }

    /// Detaches the underlying Rust `F9Runtime` pointer before shutdown so SwiftUI
    /// window-close delegates (e.g. `windowWillClose` reverting preview) never touch freed memory.
    public func detachRuntime() {
        appearanceObservation = nil
        runtime = nil
        consoleView = nil
    }

    private func readJsonBytes(_ query: (UnsafeMutablePointer<UInt8>?, Int) -> Int) -> Data? {
        let needed = query(nil, 0)
        guard needed > 0 else { return nil }
        var buf = [UInt8](repeating: 0, count: needed)
        let written = buf.withUnsafeMutableBufferPointer { ptr in
            query(ptr.baseAddress, needed)
        }
        guard written > 0 else { return nil }
        return Data(buf.prefix(written))
    }

    public func reload(includeThemes: Bool? = nil) {
        guard let runtime = runtime else { return }
        if let includeThemes { includeThemeCatalog = includeThemes }
        var buffer = Data(count: 64 * 1024)
        func readSnapshot() -> Int {
            buffer.withUnsafeMutableBytes { raw in
                let bytes = raw.bindMemory(to: UInt8.self)
                return f9_runtime_config_snapshot_json(runtime, includeThemeCatalog, bytes.baseAddress, bytes.count)
            }
        }
        var written = readSnapshot()
        if written > buffer.count {
            buffer = Data(count: written)
            written = readSnapshot()
        }
        guard written > 0, written <= buffer.count else { return }
        if let decoded = try? JSONDecoder().decode(ConfigSnapshotDTO.self, from: buffer.prefix(written)) {
            self.snapshot = decoded
        }
    }

    public func loadTheme(name: String, for slot: ThemeSlotDTO = .always) -> ThemeDraftDTO? {
        guard let runtime = runtime else { return nil }
        guard let data = readJsonBytes({ ptr, cap in
            name.withCString { cStr in
                f9_runtime_load_theme_json(runtime, slot.code, cStr, ptr, cap)
            }
        }) else {
            return nil
        }
        return try? JSONDecoder().decode(ThemeDraftDTO.self, from: data)
    }

    public func loadAbout() -> AboutInfoDTO? {
        guard let runtime = runtime else { return nil }
        guard let data = readJsonBytes({ ptr, cap in
            f9_runtime_about_json(runtime, ptr, cap)
        }) else {
            return nil
        }
        return try? JSONDecoder().decode(AboutInfoDTO.self, from: data)
    }

    public func beginLivePreviewSession() {
        if let view = consoleView, savedFontName == nil, !savedFontIsStale {
            savedFontName = view.renderer.fontName
            savedFontSize = view.renderer.fontSize
        }
    }

    private func endLivePreviewSession() {
        savedFontName = nil
        savedFontSize = nil
        savedFontIsStale = false
    }

    /// Passes the macOS appearance on to Rust, now and whenever it changes.
    public func followSystemAppearance() {
        syncSystemAppearance()
        appearanceObservation = NSApplication.shared.observe(\.effectiveAppearance) { [weak self] _, _ in
            // Rust refuses a change that arrives while it is calling the host.
            DispatchQueue.main.async { self?.syncSystemAppearance() }
        }
    }

    private func syncSystemAppearance() {
        guard let runtime = runtime,
              f9_runtime_set_dark_appearance(runtime, NSApplication.shared.isDarkAppearance) else { return }
        if savedFontName != nil {
            endLivePreviewSession()
            savedFontIsStale = true
        }
        consoleView?.syncThemeAssets(keepingZoom: true)
    }

    @discardableResult
    public func previewTheme(_ spec: ThemeSpecDTO, for slot: ThemeSlotDTO = .always) -> Bool {
        guard let runtime = runtime else { return false }
        beginLivePreviewSession()
        guard let encoded = try? JSONEncoder().encode(spec) else { return false }
        let ok = encoded.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self).baseAddress
            return f9_runtime_preview_theme_json(runtime, slot.code, bytes, encoded.count)
        }
        if ok, let view = consoleView {
            view.syncThemeAssets()
            let targetFamily = spec.manifest.font.family ?? view.renderer.fontName
            let targetSize = spec.manifest.font.size.map { CGFloat($0) } ?? view.renderer.fontSize
            if targetFamily != view.renderer.fontName || abs(targetSize - view.renderer.fontSize) > 0.1 {
                view.reloadFont(name: targetFamily, size: targetSize)
            }
            view.needsDisplay = true
        }
        return ok
    }

    @discardableResult
    public func revertThemePreview() -> Bool {
        guard let runtime = runtime else { return false }
        let ok = f9_runtime_revert_theme_preview(runtime)
        if let view = consoleView {
            view.syncThemeAssets()
            if let origName = savedFontName, let origSize = savedFontSize {
                view.reloadFont(name: origName, size: origSize)
            }
            view.needsDisplay = true
        }
        endLivePreviewSession()
        reload()
        return ok
    }

    /// Writes a user theme and previews it; `commitSettings` with its name activates it.
    @discardableResult
    public func saveUserTheme(_ spec: ThemeSpecDTO, for slot: ThemeSlotDTO = .always, sourceThemeName: String?) -> Bool {
        guard let runtime = runtime else { return false }
        guard let encoded = try? JSONEncoder().encode(spec) else { return false }
        let ok: Bool = encoded.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self).baseAddress
            if let src = sourceThemeName {
                return src.withCString { cSrc in
                    f9_runtime_save_theme_json(runtime, slot.code, bytes, encoded.count, cSrc)
                }
            } else {
                return f9_runtime_save_theme_json(runtime, slot.code, bytes, encoded.count, nil)
            }
        }
        if ok {
            consoleView?.syncThemeAssets()
            reload()
            statusMessage = "Saved theme '\(spec.manifest.name)'"
        }
        return ok
    }

    @discardableResult
    public func commitSettings(_ settings: AppSettingsDTO) -> Bool {
        guard let runtime = runtime else { return false }
        guard let encoded = try? JSONEncoder().encode(settings) else { return false }
        let ok = encoded.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self).baseAddress
            return f9_runtime_commit_settings_json(runtime, bytes, encoded.count)
        }
        if ok {
            endLivePreviewSession()
            if let view = consoleView {
                view.syncThemeAssets()
                view.needsDisplay = true
            }
            reload()
            statusMessage = "Settings saved"
        } else {
            statusMessage = "Could not save settings or the active theme"
        }
        return ok
    }

    @discardableResult
    public func commitSites(_ sites: SitesFileDTO) -> Bool {
        guard let runtime = runtime else { return false }
        guard let encoded = try? JSONEncoder().encode(sites) else { return false }
        let ok = encoded.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self).baseAddress
            return f9_runtime_commit_sites_json(runtime, bytes, encoded.count)
        }
        if ok {
            reload()
            statusMessage = "Sites saved"
        }
        return ok
    }

    @discardableResult
    public func commitAssociations(_ associations: AssociationsFileDTO) -> Bool {
        guard let runtime = runtime else { return false }
        guard let encoded = try? JSONEncoder().encode(associations) else { return false }
        let ok = encoded.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self).baseAddress
            return f9_runtime_commit_associations_json(runtime, bytes, encoded.count)
        }
        if ok {
            reload()
            statusMessage = "Associations saved"
        }
        return ok
    }

    @discardableResult
    public func commitUserMenu(_ menu: UserMenuFileDTO) -> Bool {
        guard let runtime = runtime else { return false }
        guard let encoded = try? JSONEncoder().encode(menu) else { return false }
        let ok = encoded.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self).baseAddress
            return f9_runtime_commit_user_menu_json(runtime, bytes, encoded.count)
        }
        if ok {
            reload()
            statusMessage = "User menu saved"
        }
        return ok
    }

    @discardableResult
    public func connectSite(named name: String) -> Bool {
        guard let runtime = runtime else { return false }
        let ok = name.withCString { cName in
            f9_runtime_connect_site(runtime, cName)
        }
        if ok {
            consoleView?.needsDisplay = true
            statusMessage = "Connected to '\(name)'"
        } else {
            statusMessage = "Could not connect to '\(name)'"
        }
        return ok
    }

    /// Resolves a Fluent message ID via Rust `f9-core::FluentLocalizer`, falling back to `fallback`.
    public func localize(_ key: String, fallback: String) -> String {
        guard let runtime = runtime else { return fallback }
        var buf = [UInt8](repeating: 0, count: 512)
        let written: Int = key.withCString { cKey in
            buf.withUnsafeMutableBufferPointer { ptr in
                Int(f9_runtime_localize_text(runtime, cKey, ptr.baseAddress, ptr.count))
            }
        }
        if written > 0, written < buf.count,
           let resolved = String(bytes: buf[0..<written], encoding: .utf8),
           !resolved.isEmpty {
            return resolved
        }
        return fallback
    }
}

import AppKit
import SwiftUI

enum F9SettingsTab: String, CaseIterable, Identifiable {
    case system = "System"
    case panels = "Panels"
    case interfaceTab = "Interface"
    case editor = "Editor"
    case viewer = "Viewer"
    case terminal = "Terminal"
    case associations = "Associations"
    case themes = "Themes & Appearance"

    var id: String { rawValue }

    var localizationKey: String {
        switch self {
        case .system: return "ui-settings-tab-system"
        case .panels: return "ui-settings-tab-panels"
        case .interfaceTab: return "ui-settings-tab-interface"
        case .editor: return "ui-settings-tab-editor"
        case .viewer: return "ui-settings-tab-viewer"
        case .terminal: return "ui-settings-tab-terminal"
        case .associations: return "ui-settings-tab-associations"
        case .themes: return "ui-settings-tab-themes"
        }
    }

    var symbol: String {
        switch self {
        case .system: return "gearshape"
        case .panels: return "sidebar.squares.left"
        case .interfaceTab: return "macwindow"
        case .editor: return "square.and.pencil"
        case .viewer: return "doc.text"
        case .terminal: return "terminal"
        case .associations: return "link"
        case .themes: return "paintpalette"
        }
    }
}

/// Bridges native macOS `NSFontPanel` (`NSFontManager`) selections back into SwiftUI bindings.
final class F9FontPanelCoordinator: NSObject {
    var onFontSelected: ((String, UInt16) -> Void)?

    func openFontPanel(currentFamily: String, currentSize: UInt16) {
        let font = NSFont(name: currentFamily, size: CGFloat(currentSize))
            ?? NSFont.monospacedSystemFont(ofSize: CGFloat(currentSize), weight: .regular)
        let mgr = NSFontManager.shared
        mgr.target = self
        mgr.action = #selector(changeFont(_:))
        mgr.setSelectedFont(font, isMultiple: false)
        mgr.orderFrontFontPanel(self)
    }

    @objc func changeFont(_ sender: Any?) {
        let base = NSFont.monospacedSystemFont(ofSize: 15, weight: .regular)
        let converted = NSFontManager.shared.convert(base)
        let clampedSize = UInt16(max(8, min(48, Int(round(converted.pointSize)))))
        onFontSelected?(converted.familyName ?? converted.fontName, clampedSize)
    }
}

/// Statically linked SwiftUI **Settings & Themes Customizer** window.
///
/// All persistence, validation, live theme preview/revert, and atomic user-theme bundle
/// staging happen exclusively in Rust via `F9ConfigBridge`.
struct F9SettingsRootView: View {
    @ObservedObject var bridge: F9ConfigBridge
    @State var selectedTab: F9SettingsTab
    let onDismiss: () -> Void

    @State private var draftSettings: AppSettingsDTO
    @State private var draftAssociations: AssociationsFileDTO
    /// The themes loaded since the last commit or revert; the one of `editedSlot` is on screen.
    @State private var themeDrafts: [ThemeSlotDTO: ThemeDraftDTO]
    @State private var editedSlot: ThemeSlotDTO
    @State private var selectedAssociationIndex: Int?
    @State private var selectedHighlightIndex: Int?
    @State private var highlightEditState: HighlightRuleState = .normal
    @State private var highlightEditTarget: HighlightRuleTarget = .file
    @State private var highlightSheetContext: HighlightRuleSheetContext?
    @State private var showResetHighlightsAlert: Bool = false
    @State private var colorSection: Int = 0 // 0 = UI, 1 = Syntax, 2 = File Highlighting
    @State private var customSaveName: String = ""
    @State private var showSaveAsAlert: Bool = false
    @State private var themeBanner: String = ""
    @State private var fontCoordinator = F9FontPanelCoordinator()

    init(bridge: F9ConfigBridge, initialTab: F9SettingsTab = .system, onDismiss: @escaping () -> Void) {
        self.bridge = bridge
        self._selectedTab = State(initialValue: initialTab)
        self.onDismiss = onDismiss
        let snap = bridge.snapshot!
        self._draftSettings = State(initialValue: snap.settings)
        self._draftAssociations = State(initialValue: snap.associations)
        self._themeDrafts = State(initialValue: [
            snap.theme_slot: ThemeDraftDTO(theme: snap.active_theme, source_name: snap.theme_source)
        ])
        self._editedSlot = State(initialValue: snap.theme_slot)
        self._selectedHighlightIndex = State(initialValue: snap.active_theme.highlights.rules.isEmpty ? nil : 0)
    }

    var body: some View {
        VStack(spacing: 0) {
            NavigationSplitView {
                List(F9SettingsTab.allCases, selection: $selectedTab) { tab in
                    Label(
                        bridge.localize(tab.localizationKey, fallback: tab.rawValue),
                        systemImage: tab.symbol
                    )
                    .tag(tab)
                }
                .navigationSplitViewColumnWidth(min: 175, ideal: 195, max: 220)
            } detail: {
                Group {
                    switch selectedTab {
                    case .system:
                        systemTab
                    case .panels:
                        panelsTab
                    case .interfaceTab:
                        interfaceTab
                    case .editor:
                        editorTab
                    case .viewer:
                        viewerTab
                    case .terminal:
                        terminalTab
                    case .associations:
                        associationsTab
                    case .themes:
                        themesTab
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }

            Divider()

            HStack {
                if !themeBanner.isEmpty {
                    Text(themeBanner)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else if !bridge.statusMessage.isEmpty {
                    Text(bridge.statusMessage)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Cancel") {
                    bridge.revertThemePreview()
                    onDismiss()
                }
                .keyboardShortcut(.cancelAction)

                Button("Apply") {
                    _ = commitAll()
                }

                Button("OK") {
                    if commitAll() { onDismiss() }
                }
                .keyboardShortcut(.defaultAction)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
        }
        .frame(minWidth: 780, minHeight: 520)
        .onAppear {
            bridge.beginLivePreviewSession()
        }
        .onChange(of: selectedTab) { _, tab in
            if tab == .themes && bridge.snapshot?.themes.isEmpty == true {
                bridge.reload(includeThemes: true)
            }
        }
        .alert("Save Custom Theme", isPresented: $showSaveAsAlert) {
            TextField("Theme Name", text: $customSaveName)
            Button("Save") {
                saveCustomTheme(named: customSaveName)
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("The theme is saved as <Theme Name>.toml in your F9 themes folder.")
        }
    }

    // MARK: - System Tab

    private var systemTab: some View {
        Form {
            Section("Deletion & Search") {
                Toggle("Move deleted files to macOS Trash by default", isOn: $draftSettings.system.delete_to_trash)
                Toggle("Use Spotlight index in Find File (Alt+F7)", isOn: $draftSettings.system.find_use_spotlight)
            }
            Section("History & Setup") {
                Toggle("Save command, folder, and view history", isOn: $draftSettings.system.save_history)
                Stepper("History limit: \(draftSettings.system.history_limit)", value: $draftSettings.system.history_limit, in: 32...4096, step: 32)
                Toggle("Auto-save configuration on exit", isOn: $draftSettings.system.auto_save_setup)
            }
            Section("Privilege Escalation (sudo)") {
                Toggle("Enable on-demand sudo elevation helper", isOn: $draftSettings.system.sudo_enabled)
                Toggle("Confirm before elevated file modification", isOn: $draftSettings.system.sudo_confirm_modify)
                Stepper(
                    "Sudo session timeout: \(draftSettings.system.sudo_password_expiration_secs)s",
                    value: $draftSettings.system.sudo_password_expiration_secs,
                    in: 60...3600,
                    step: 60
                )
            }
        }
        .formStyle(.grouped)
    }

    // MARK: - Panels Tab

    private var panelsTab: some View {
        Form {
            Section("Visibility & Selection") {
                Toggle("Show hidden dotfiles (Ctrl+H)", isOn: $draftSettings.panels.show_hidden)
                Toggle("Highlight files by theme rules", isOn: $draftSettings.panels.highlight_files)
                Button("Configure Files Highlighting Rules…") {
                    colorSection = 2
                    selectedTab = .themes
                }
                .controlSize(.small)
                Toggle("Include folders when selecting by mask, selecting all or inverting", isOn: $draftSettings.panels.select_folders)
            }
            Section("Navigation") {
                Toggle("Open Change Location with Ctrl+PgUp at the filesystem root",
                       isOn: $draftSettings.panels.parent_at_root_opens_location)
                Toggle("Open folders when moving the tree cursor",
                       isOn: $draftSettings.panels.tree_auto_change_folder)
            }
            Section("Panel Chrome") {
                Toggle("Show column titles", isOn: $draftSettings.panels.show_column_titles)
                Toggle("Show panel status line", isOn: $draftSettings.panels.show_panel_status)
                Toggle("Show folder totals footer", isOn: $draftSettings.panels.show_panel_totals)
                Toggle("Show free disk space in the footer", isOn: $draftSettings.panels.show_free_space)
                Toggle("Show panel scrollbar", isOn: $draftSettings.panels.show_panel_scrollbar)
                Toggle("Show sort mode indicator", isOn: $draftSettings.panels.show_sort_mode)
            }
            Section("Auto-Refresh (FSEvents)") {
                Toggle("Auto-update panels on filesystem changes", isOn: $draftSettings.panels.auto_update_enabled)
                Stepper(
                    "Only in folders with at most \(draftSettings.panels.auto_update_limit) entries",
                    value: $draftSettings.panels.auto_update_limit,
                    in: 100...50_000,
                    step: 250
                )
                .disabled(!draftSettings.panels.auto_update_enabled)
            }
        }
        .formStyle(.grouped)
    }

    // MARK: - Interface Tab

    private var interfaceTab: some View {
        Form {
            Section("Chrome & Input") {
                Toggle("Show F1–F12 key bar", isOn: $draftSettings.interface.show_key_bar)
                Toggle("Always show F9 top menu bar", isOn: $draftSettings.interface.show_menu_bar)
                Stepper(
                    "Console lines below panels: \(draftSettings.interface.panel_console_lines)",
                    value: $draftSettings.interface.panel_console_lines,
                    in: 1...10
                )
                Picker("Input cursor", selection: $draftSettings.interface.blink_input_cursor) {
                    Text("Blinking").tag(true)
                    Text("Static").tag(false)
                }
                Picker("Input cursor shape", selection: $draftSettings.interface.input_cursor_shape) {
                    Text("Underline").tag(InputCursorShapeDTO.underline)
                    Text("Block").tag(InputCursorShapeDTO.block)
                }
                Toggle("Enable mouse interaction & QuickEdit selection", isOn: $draftSettings.interface.mouse_enabled)
            }
            Section("Console Font Override") {
                HStack {
                    Text("Font: \(draftSettings.interface.console_font_name ?? "Theme Default") (\(draftSettings.interface.console_font_size.map(String.init) ?? "Auto") pt)")
                    Spacer()
                    Button("Choose Font…") {
                        fontCoordinator.onFontSelected = { family, size in
                            draftSettings.interface.console_font_name = family
                            draftSettings.interface.console_font_size = size
                            draftTheme.manifest.font.family = family
                            draftTheme.manifest.font.size = size
                            triggerLivePreview()
                        }
                        fontCoordinator.openFontPanel(
                            currentFamily: draftSettings.interface.console_font_name ?? draftTheme.manifest.font.family ?? "Menlo",
                            currentSize: draftSettings.interface.console_font_size ?? draftTheme.manifest.font.size ?? 15
                        )
                    }
                    Button("Reset") {
                        draftSettings.interface.console_font_name = nil
                        draftSettings.interface.console_font_size = nil
                    }
                }
            }
        }
        .formStyle(.grouped)
    }

    // MARK: - Editor Tab

    private var editorTab: some View {
        Form {
            Section("Indentation") {
                Stepper("Tab size: \(draftSettings.editor.tab_size) spaces", value: $draftSettings.editor.tab_size, in: 1...16)
                Toggle("Expand tabs to spaces", isOn: $draftSettings.editor.expand_tabs)
                Toggle("Auto-indent new lines", isOn: $draftSettings.editor.auto_indent)
            }
            Section("Code Intelligence") {
                Toggle("Enable Tree-sitter syntax highlighting", isOn: $draftSettings.editor.syntax_highlighting)
                Toggle("Show Git diff gutter markers", isOn: $draftSettings.editor.git_gutter)
            }
            Section("Display") {
                Toggle("Show line numbers", isOn: $draftSettings.editor.line_numbers)
                Toggle("Show scrollbar", isOn: $draftSettings.editor.scrollbar)
            }
        }
        .formStyle(.grouped)
    }

    // MARK: - Viewer Tab

    private var viewerTab: some View {
        Form {
            Section("Display") {
                Toggle("Show line numbers", isOn: $draftSettings.viewer.line_numbers)
                Toggle("Show scrollbar", isOn: $draftSettings.viewer.scrollbar)
            }
        }
        .formStyle(.grouped)
    }

    // MARK: - Terminal Tab

    private var terminalTab: some View {
        Form {
            Section("Shell & Scrollback") {
                TextField("Custom shell path (empty = $SHELL)", text: $draftSettings.terminal.shell_path)
                TextField(
                    "Shell arguments (empty = login shell)",
                    text: Binding(
                        get: { draftSettings.terminal.shell_args.joined(separator: " ") },
                        set: { draftSettings.terminal.shell_args = $0.split(separator: " ").map(String.init) }
                    )
                )
                Toggle("Draw a colored rule after each panel command", isOn: $draftSettings.terminal.command_separator)
                TextField(
                    "Fallback prompt ($u user, $n host, $w folder, $p path, $# # or $)",
                    text: $draftSettings.terminal.prompt_format
                )
                Stepper(
                    "Scrollback buffer: \(draftSettings.terminal.scrollback_lines) lines",
                    value: $draftSettings.terminal.scrollback_lines,
                    in: 500...100_000,
                    step: 1000
                )
            }
            Section("Safety & Keyboard") {
                Toggle("Confirm before pasting multi-line text into the terminal", isOn: $draftSettings.terminal.confirm_multiline_paste)
                Toggle("Enable bracketed paste mode", isOn: $draftSettings.terminal.bracketed_paste)
                Toggle("Use Option as Meta (ESC prefix); otherwise it types special characters", isOn: $draftSettings.terminal.alt_as_meta)
            }
        }
        .formStyle(.grouped)
    }

    // MARK: - Associations Tab

    private var associationsTab: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 8) {
                Text("File Associations")
                    .font(.headline)
                List(selection: $selectedAssociationIndex) {
                    ForEach(Array(draftAssociations.rules.enumerated()), id: \.offset) { idx, rule in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(rule.description.isEmpty ? "(Untitled)" : rule.description)
                                .fontWeight(.medium)
                            Text(rule.mask)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .tag(idx)
                    }
                }
                .listStyle(.bordered)
                HStack(spacing: 6) {
                    Button("+") {
                        draftAssociations.rules.append(
                            FileAssociationDTO(
                                description: "New Rule",
                                mask: "*.txt",
                                execute: "open !.!",
                                view: nil,
                                edit: nil
                            )
                        )
                        selectedAssociationIndex = draftAssociations.rules.count - 1
                    }
                    Button("−") {
                        if let idx = selectedAssociationIndex, draftAssociations.rules.indices.contains(idx) {
                            draftAssociations.rules.remove(at: idx)
                            selectedAssociationIndex = draftAssociations.rules.isEmpty ? nil : max(0, idx - 1)
                        }
                    }
                    .disabled(selectedAssociationIndex == nil)
                    Button("Up") {
                        if let idx = selectedAssociationIndex, idx > 0 {
                            draftAssociations.rules.swapAt(idx, idx - 1)
                            selectedAssociationIndex = idx - 1
                        }
                    }
                    .disabled((selectedAssociationIndex ?? 0) == 0)
                    Button("Down") {
                        if let idx = selectedAssociationIndex, idx + 1 < draftAssociations.rules.count {
                            draftAssociations.rules.swapAt(idx, idx + 1)
                            selectedAssociationIndex = idx + 1
                        }
                    }
                    .disabled(selectedAssociationIndex == nil || (selectedAssociationIndex ?? 0) + 1 >= draftAssociations.rules.count)
                }
            }
            .frame(width: 230)

            Divider()

            if let idx = selectedAssociationIndex, draftAssociations.rules.indices.contains(idx) {
                Form {
                    TextField("Description", text: $draftAssociations.rules[idx].description)
                    TextField("File Mask (e.g. *.md;*.txt)", text: $draftAssociations.rules[idx].mask)
                    TextField("Execute (Enter)", text: optionalStringBinding($draftAssociations.rules[idx].execute))
                    TextField("View (F3)", text: optionalStringBinding($draftAssociations.rules[idx].view))
                    TextField("Edit (F4)", text: optionalStringBinding($draftAssociations.rules[idx].edit))
                    TextField("Alternate View (Option+F3)", text: optionalStringBinding($draftAssociations.rules[idx].alternate_view))
                    TextField("Alternate Edit (Option+F4)", text: optionalStringBinding($draftAssociations.rules[idx].alternate_edit))
                }
                .formStyle(.grouped)
            } else {
                Text("Select or add a file association rule.")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .padding(14)
    }

    // MARK: - Themes & Appearance Tab

    private var themesTab: some View {
        VStack(alignment: .leading, spacing: 10) {
            Toggle("Change theme with the macOS light and dark appearance", isOn: Binding(
                get: { draftSettings.interface.theme_follows_system },
                set: { follows in
                    let current: ThemeSlotDTO = NSApplication.shared.isDarkAppearance ? .dark : .light
                    if editTheme(for: follows ? current : .always) {
                        draftSettings.interface.theme_follows_system = follows
                    }
                }
            ))
            .toggleStyle(.switch)

            if draftSettings.interface.theme_follows_system {
                HStack(spacing: 20) {
                    themePicker("Light mode:", slot: .light)
                    themePicker("Dark mode:", slot: .dark)
                }
            }

            HStack(spacing: 10) {
                if draftSettings.interface.theme_follows_system {
                    Picker("Edit:", selection: Binding(
                        get: { editedSlot },
                        set: { slot in _ = editTheme(for: slot) }
                    )) {
                        Text("Light").tag(ThemeSlotDTO.light)
                        Text("Dark").tag(ThemeSlotDTO.dark)
                    }
                    .pickerStyle(.segmented)
                    .frame(width: 180)
                } else {
                    themePicker("Theme:", slot: .always)
                }

                Spacer()

                Button("Save Theme") {
                    saveActiveTheme()
                }
                Button("Save As…") {
                    customSaveName = "\(draftTheme.manifest.name) Custom"
                    showSaveAsAlert = true
                }
                Button("Revert Preview") {
                    bridge.revertThemePreview()
                    showCommittedTheme()
                    themeBanner = "Reverted to committed theme"
                }
            }

            HStack(spacing: 16) {
                Picker("Chrome Style:", selection: Binding(
                    get: { draftTheme.manifest.chrome.style },
                    set: { newStyle in
                        draftTheme.manifest.chrome.style = newStyle
                        triggerLivePreview()
                    }
                )) {
                    ForEach(ChromeStyleDTO.allCases) { style in
                        Text(style.displayName).tag(style)
                    }
                }
                .frame(width: 220)

                Text("Font: \(draftTheme.manifest.font.family ?? "Menlo") \(draftTheme.manifest.font.size ?? 15)pt")
                    .font(.caption)
                Button("Font Panel…") {
                    fontCoordinator.onFontSelected = { family, size in
                        draftTheme.manifest.font.family = family
                        draftTheme.manifest.font.size = size
                        draftSettings.interface.console_font_name = family
                        draftSettings.interface.console_font_size = size
                        triggerLivePreview()
                    }
                    fontCoordinator.openFontPanel(
                        currentFamily: draftTheme.manifest.font.family ?? "Menlo",
                        currentSize: draftTheme.manifest.font.size ?? 15
                    )
                }
                Stepper(
                    "",
                    value: Binding(
                        get: { Int(draftTheme.manifest.font.size ?? 15) },
                        set: { newSize in
                            draftTheme.manifest.font.size = UInt16(newSize)
                            draftSettings.interface.console_font_size = UInt16(newSize)
                            triggerLivePreview()
                        }
                    ),
                    in: 9...36
                )
                .labelsHidden()
            }

            HStack(spacing: 14) {
                liveChromeToggle("Procedural Box Drawing", keyPath: \.procedural_box_drawing)
                liveChromeToggle("Button Shadows", keyPath: \.button_shadows)
                liveChromeToggle("Graphical Controls", keyPath: \.graphical_controls)
                liveChromeToggle("Scrollbars", keyPath: \.graphical_scrollbars)
                liveChromeToggle("Thin Panel Top", keyPath: \.thin_panel_top)
            }
            .font(.caption)

            Picker("Palette Section", selection: $colorSection) {
                Text("UI Colors (\(draftTheme.colors.ui.count))").tag(0)
                Text("Syntax Colors (\(draftTheme.colors.syntax.count))").tag(1)
                Text("File Highlighting (\(draftTheme.highlights.rules.count))").tag(2)
            }
            .pickerStyle(.segmented)

            if colorSection == 0 {
                colorRoleTable(isSyntax: false)
            } else if colorSection == 1 {
                colorRoleTable(isSyntax: true)
            } else {
                highlightingRulesEditor
            }
        }
        .padding(14)
    }

    private func themePicker(_ title: String, slot: ThemeSlotDTO) -> some View {
        Picker(title, selection: Binding(
            get: { draftSettings.interface[themeFor: slot] },
            set: { name in chooseTheme(name, for: slot) }
        )) {
            ForEach(themeChoices(for: slot), id: \.name) { choice in
                Text(choice.label).tag(choice.name)
            }
        }
        .frame(width: 260)
    }

    /// The catalog, with the slot's saved and chosen themes even when it does not list them.
    private func themeChoices(for slot: ThemeSlotDTO) -> [(name: String, label: String)] {
        var choices = (bridge.snapshot?.themes ?? []).map { summary in
            (name: summary.name,
             label: summary.is_user_theme && summary.name != "User Custom" ? "\(summary.name) (User)" : summary.name)
        }
        for name in [bridge.snapshot?.settings.interface[themeFor: slot], draftSettings.interface[themeFor: slot]] {
            if let name, !choices.contains(where: { $0.name == name }) {
                choices.append((name: name, label: name))
            }
        }
        return choices
    }

    private func liveChromeToggle(_ label: String, keyPath: WritableKeyPath<ThemeChromeSpecDTO, Bool>) -> some View {
        Toggle(label, isOn: Binding(
            get: { draftTheme.manifest.chrome[keyPath: keyPath] },
            set: { val in
                draftTheme.manifest.chrome[keyPath: keyPath] = val
                triggerLivePreview()
            }
        ))
    }

    private func colorRoleTable(isSyntax: Bool) -> some View {
        let keys = isSyntax
            ? draftTheme.colors.syntax.keys.sorted()
            : draftTheme.colors.ui.keys.sorted()
        return ScrollView {
            LazyVStack(spacing: 6) {
                ForEach(keys, id: \.self) { role in
                    let pair = (isSyntax ? draftTheme.colors.syntax[role] : draftTheme.colors.ui[role])
                        ?? ThemeColorPairDTO(fg: "#FFFFFF", bg: "#000000")
                    HStack(spacing: 12) {
                        Text(role)
                            .font(.system(size: 12, design: .monospaced))
                            .frame(width: 210, alignment: .leading)
                        Text("Sample Aa")
                            .font(.system(size: 12, design: .monospaced))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 2)
                            .foregroundStyle(Color(f9Hex: pair.fg))
                            .background(Color(f9Hex: pair.bg))
                            .cornerRadius(3)
                        Spacer()
                        ColorPicker("FG", selection: Binding(
                            get: { Color(f9Hex: pair.fg) },
                            set: { color in
                                updateColor(role: role, isSyntax: isSyntax, fg: color.toF9Hex(), bg: pair.bg)
                            }
                        ), supportsOpacity: false)
                        .frame(width: 72)
                        ColorPicker("BG", selection: Binding(
                            get: { Color(f9Hex: pair.bg) },
                            set: { color in
                                updateColor(role: role, isSyntax: isSyntax, fg: pair.fg, bg: color.toF9Hex())
                            }
                        ), supportsOpacity: false)
                        .frame(width: 72)
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                }
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
        .cornerRadius(6)
    }

    private var highlightingRulesEditor: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Text("On")
                        .frame(width: 28, alignment: .center)
                    Text("Rule")
                        .frame(width: 170, alignment: .leading)
                    Text("Mask / Group")
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text("Mark")
                        .frame(width: 44, alignment: .center)
                    Text("Preview")
                        .frame(width: 120, alignment: .center)
                }
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Color(nsColor: .controlBackgroundColor))

                Divider()

                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(Array(draftTheme.highlights.rules.enumerated()), id: \.offset) { idx, rule in
                            highlightRuleRow(idx: idx, rule: rule)
                            Divider()
                        }
                    }
                }
                .background(Color(nsColor: .textBackgroundColor))
            }
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .stroke(Color(nsColor: .separatorColor), lineWidth: 1)
            )

            HStack(spacing: 8) {
                let selectedIsDefault: Bool = {
                    guard let idx = selectedHighlightIndex, draftTheme.highlights.rules.indices.contains(idx) else {
                        return false
                    }
                    return draftTheme.highlights.rules[idx].isDefaultRule
                }()
                let prevIsDefault: Bool = {
                    guard let idx = selectedHighlightIndex, idx > 0, draftTheme.highlights.rules.indices.contains(idx - 1) else {
                        return false
                    }
                    return draftTheme.highlights.rules[idx - 1].isDefaultRule
                }()

                Button("Add…") {
                    let minInsert = draftTheme.highlights.rules.first?.isDefaultRule == true ? 1 : 0
                    let insertIndex: Int
                    if let cur = selectedHighlightIndex, draftTheme.highlights.rules.indices.contains(cur) {
                        insertIndex = max(minInsert, cur + 1)
                    } else {
                        insertIndex = max(minInsert, draftTheme.highlights.rules.count)
                    }
                    let fresh = HighlightRuleDTO(name: "New Rule", enabled: true, mask: "*")
                    highlightSheetContext = HighlightRuleSheetContext(
                        ruleIndex: insertIndex,
                        isNew: true,
                        rule: fresh
                    )
                }
                .controlSize(.small)

                Button("Edit…") {
                    if let idx = selectedHighlightIndex,
                       draftTheme.highlights.rules.indices.contains(idx),
                       !draftTheme.highlights.rules[idx].isDefaultRule {
                        highlightSheetContext = HighlightRuleSheetContext(
                            ruleIndex: idx,
                            isNew: false,
                            rule: draftTheme.highlights.rules[idx]
                        )
                    }
                }
                .controlSize(.small)
                .disabled(selectedHighlightIndex == nil || selectedIsDefault)

                Button("Delete") {
                    if let idx = selectedHighlightIndex,
                       draftTheme.highlights.rules.indices.contains(idx),
                       !draftTheme.highlights.rules[idx].isDefaultRule {
                        draftTheme.highlights.rules.remove(at: idx)
                        if draftTheme.highlights.rules.isEmpty {
                            selectedHighlightIndex = nil
                        } else {
                            selectedHighlightIndex = min(idx, draftTheme.highlights.rules.count - 1)
                        }
                        triggerLivePreview()
                    }
                }
                .controlSize(.small)
                .disabled(selectedHighlightIndex == nil || selectedIsDefault)

                Button("↑") {
                    if let idx = selectedHighlightIndex,
                       idx > 0,
                       idx < draftTheme.highlights.rules.count,
                       !draftTheme.highlights.rules[idx].isDefaultRule,
                       !draftTheme.highlights.rules[idx - 1].isDefaultRule {
                        draftTheme.highlights.rules.swapAt(idx, idx - 1)
                        selectedHighlightIndex = idx - 1
                        triggerLivePreview()
                    }
                }
                .controlSize(.small)
                .disabled((selectedHighlightIndex ?? 0) <= 0 || selectedIsDefault || prevIsDefault)

                Button("↓") {
                    if let idx = selectedHighlightIndex,
                       idx + 1 < draftTheme.highlights.rules.count,
                       !draftTheme.highlights.rules[idx].isDefaultRule {
                        draftTheme.highlights.rules.swapAt(idx, idx + 1)
                        selectedHighlightIndex = idx + 1
                        triggerLivePreview()
                    }
                }
                .controlSize(.small)
                .disabled(selectedHighlightIndex == nil || selectedIsDefault || (selectedHighlightIndex ?? 0) + 1 >= draftTheme.highlights.rules.count)

                Spacer()

                Button("Reset Defaults") {
                    showResetHighlightsAlert = true
                }
                .controlSize(.small)
            }

            highlightInlineEditorBox
        }
        .sheet(item: $highlightSheetContext) { ctx in
            HighlightRuleCriteriaSheet(
                initialRule: ctx.rule,
                isNew: ctx.isNew,
                onSave: { updated in
                    if ctx.isNew {
                        let pos = min(ctx.ruleIndex, draftTheme.highlights.rules.count)
                        draftTheme.highlights.rules.insert(updated, at: pos)
                        selectedHighlightIndex = pos
                    } else if draftTheme.highlights.rules.indices.contains(ctx.ruleIndex) {
                        draftTheme.highlights.rules[ctx.ruleIndex] = updated
                    }
                    highlightSheetContext = nil
                    triggerLivePreview()
                },
                onCancel: {
                    highlightSheetContext = nil
                }
            )
        }
        .alert("Reset Files Highlighting?", isPresented: $showResetHighlightsAlert) {
            Button("Reset", role: .destructive) {
                if let defaults = bridge.loadTheme(name: sourceThemeName) ?? bridge.loadTheme(name: "F9 Classic") {
                    draftTheme.highlights = defaults.theme.highlights
                    selectedHighlightIndex = draftTheme.highlights.rules.isEmpty ? nil : 0
                    triggerLivePreview()
                    themeBanner = "Restored default file highlighting rules"
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Restore all file highlighting rules to the defaults for '\(selectedThemeName)'?")
        }
    }

    private func highlightRuleRow(idx: Int, rule: HighlightRuleDTO) -> some View {
        let isSelected = selectedHighlightIndex == idx
        let isBase = rule.isDefaultRule
        let resolved = resolveHighlightPreview(rule: rule, target: .file, state: .normal)
        let maskDisplay = isBase ? "(Base for all items)" : (rule.ignore_mask ? "(Any)" : (rule.mask.isEmpty ? "*" : rule.mask))
        return HStack(spacing: 8) {
            Toggle("", isOn: Binding(
                get: { isBase ? true : draftTheme.highlights.rules[idx].enabled },
                set: { newVal in
                    guard !isBase else { return }
                    draftTheme.highlights.rules[idx].enabled = newVal
                    triggerLivePreview()
                }
            ))
            .labelsHidden()
            .toggleStyle(.checkbox)
            .disabled(isBase)
            .frame(width: 28, alignment: .center)

            HStack(spacing: 5) {
                Text(rule.name.isEmpty ? "(Unnamed)" : rule.name)
                    .fontWeight(isBase ? .semibold : .regular)
                    .lineLimit(1)
                    .foregroundStyle(rule.enabled ? .primary : .secondary)
                if isBase {
                    Text("Base")
                        .font(.caption2.weight(.medium))
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(Color.accentColor.opacity(0.16))
                        .foregroundStyle(Color.accentColor)
                        .clipShape(Capsule())
                }
            }
            .frame(width: 170, alignment: .leading)

            Text(maskDisplay)
                .font(.system(size: 11, design: .monospaced))
                .lineLimit(1)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)

            Text(rule.mark)
                .font(.system(size: 12, design: .monospaced))
                .frame(width: 44, alignment: .center)

            highlightSampleCell(
                text: (rule.mark.isEmpty ? "" : rule.mark) + "sample.txt",
                resolved: resolved
            )
            .frame(width: 120)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
        .background(isSelected ? Color.accentColor.opacity(0.18) : Color.clear)
        .contentShape(Rectangle())
        .onTapGesture(count: 2) {
            selectedHighlightIndex = idx
            if !isBase {
                highlightSheetContext = HighlightRuleSheetContext(
                    ruleIndex: idx,
                    isNew: false,
                    rule: draftTheme.highlights.rules[idx]
                )
            }
        }
        .onTapGesture {
            selectedHighlightIndex = idx
        }
    }

    private var highlightInlineEditorBox: some View {
        let activeIndex: Int? = {
            guard let idx = selectedHighlightIndex, draftTheme.highlights.rules.indices.contains(idx) else {
                return nil
            }
            return idx
        }()

        return GroupBox {
            if let idx = activeIndex {
                let rule = draftTheme.highlights.rules[idx]
                let fgInherited = rule.fgHex(target: highlightEditTarget, state: highlightEditState) == nil
                let bgInherited = rule.bgHex(target: highlightEditTarget, state: highlightEditState) == nil
                let inheritedBase = inheritedSlotColors(rule: rule, target: highlightEditTarget, state: highlightEditState)
                let shownFgHex = rule.fgHex(target: highlightEditTarget, state: highlightEditState) ?? inheritedBase.fg
                let shownBgHex = rule.bgHex(target: highlightEditTarget, state: highlightEditState) ?? inheritedBase.bg
                let style = rule.slotStyle(target: highlightEditTarget, state: highlightEditState)

                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 12) {
                        Picker("State", selection: $highlightEditState) {
                            ForEach(HighlightRuleState.allCases) { st in
                                Text(st.label).tag(st)
                            }
                        }
                        .pickerStyle(.segmented)
                        .labelsHidden()
                        .frame(width: 280)

                        Picker("Target", selection: $highlightEditTarget) {
                            ForEach(HighlightRuleTarget.allCases) { tgt in
                                Text(tgt.label).tag(tgt)
                            }
                        }
                        .pickerStyle(.segmented)
                        .labelsHidden()
                        .frame(width: 160)

                        Spacer()
                    }

                    HStack(spacing: 12) {
                        HStack(spacing: 6) {
                            Text("FG:")
                                .font(.caption)
                            ColorPicker("", selection: Binding(
                                get: { Color(f9Hex: shownFgHex) },
                                set: { newColor in
                                    draftTheme.highlights.rules[idx].setFgHex(
                                        newColor.toF9Hex(),
                                        target: highlightEditTarget,
                                        state: highlightEditState
                                    )
                                    triggerLivePreview()
                                }
                            ), supportsOpacity: false)
                            .labelsHidden()
                            .disabled(fgInherited)
                            .opacity(fgInherited ? 0.45 : 1.0)

                            Toggle("Inherit", isOn: Binding(
                                get: { fgInherited },
                                set: { inherit in
                                    let val: String? = inherit ? nil : inheritedBase.fg
                                    draftTheme.highlights.rules[idx].setFgHex(
                                        val,
                                        target: highlightEditTarget,
                                        state: highlightEditState
                                    )
                                    triggerLivePreview()
                                }
                            ))
                            .controlSize(.small)
                        }

                        HStack(spacing: 6) {
                            Text("BG:")
                                .font(.caption)
                            ColorPicker("", selection: Binding(
                                get: { Color(f9Hex: shownBgHex) },
                                set: { newColor in
                                    draftTheme.highlights.rules[idx].setBgHex(
                                        newColor.toF9Hex(),
                                        target: highlightEditTarget,
                                        state: highlightEditState
                                    )
                                    triggerLivePreview()
                                }
                            ), supportsOpacity: false)
                            .labelsHidden()
                            .disabled(bgInherited)
                            .opacity(bgInherited ? 0.45 : 1.0)

                            Toggle("Inherit", isOn: Binding(
                                get: { bgInherited },
                                set: { inherit in
                                    let val: String? = inherit ? nil : inheritedBase.bg
                                    draftTheme.highlights.rules[idx].setBgHex(
                                        val,
                                        target: highlightEditTarget,
                                        state: highlightEditState
                                    )
                                    triggerLivePreview()
                                }
                            ))
                            .controlSize(.small)
                        }

                        Spacer()

                        HStack(spacing: 4) {
                            Text("Mark:")
                                .font(.caption)
                            TextField("", text: Binding(
                                get: { draftTheme.highlights.rules[idx].mark },
                                set: { newVal in
                                    let clamped = String(newVal.prefix(8))
                                    draftTheme.highlights.rules[idx].mark = clamped
                                    triggerLivePreview()
                                }
                            ))
                            .font(.system(size: 12, design: .monospaced))
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 72)
                        }
                    }

                    HStack(spacing: 14) {
                        highlightStyleToggle("Bold", value: style.bold) { v in
                            var updated = style
                            updated.bold = v
                            draftTheme.highlights.rules[idx].setSlotStyle(updated, target: highlightEditTarget, state: highlightEditState)
                            triggerLivePreview()
                        }
                        highlightStyleToggle("Underline", value: style.underline) { v in
                            var updated = style
                            updated.underline = v
                            draftTheme.highlights.rules[idx].setSlotStyle(updated, target: highlightEditTarget, state: highlightEditState)
                            triggerLivePreview()
                        }
                        highlightStyleToggle("Strikeout", value: style.strikeout) { v in
                            var updated = style
                            updated.strikeout = v
                            draftTheme.highlights.rules[idx].setSlotStyle(updated, target: highlightEditTarget, state: highlightEditState)
                            triggerLivePreview()
                        }
                        highlightStyleToggle("Inverse", value: style.inverse) { v in
                            var updated = style
                            updated.inverse = v
                            draftTheme.highlights.rules[idx].setSlotStyle(updated, target: highlightEditTarget, state: highlightEditState)
                            triggerLivePreview()
                        }
                        Spacer()
                    }
                    .font(.caption)

                    HStack(spacing: 8) {
                        ForEach(HighlightRuleState.allCases) { st in
                            let preview = resolveHighlightPreview(
                                rule: rule,
                                target: highlightEditTarget,
                                state: st
                            )
                            let prefix = (highlightEditTarget == .file && !rule.mark.isEmpty) ? rule.mark : ""
                            highlightSampleCell(text: "\(prefix)\(st.label)", resolved: preview)
                                .frame(maxWidth: .infinity)
                        }
                    }
                }
                .padding(.vertical, 2)
            } else {
                Text("Select a highlighting rule to edit foreground/background colors, inheritance, styles, and mark.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, minHeight: 96)
            }
        }
    }

    private func highlightStyleToggle(_ title: String, value: Bool, onChange: @escaping (Bool) -> Void) -> some View {
        Toggle(title, isOn: Binding(get: { value }, set: onChange))
            .controlSize(.small)
    }

    private struct ResolvedHighlightPreview {
        let fg: String
        let bg: String
        let style: HighlightSlotStyleDTO
    }

    private func fallbackPanelColors(for state: HighlightRuleState) -> ThemeColorPairDTO {
        let fallbackBox = draftTheme.colors.ui["Panel.Box"] ?? ThemeColorPairDTO(fg: "#FFFFFF", bg: "#000080")
        switch state {
        case .normal:
            return draftTheme.colors.ui["Panel.Text"]
                ?? ThemeColorPairDTO(fg: fallbackBox.fg, bg: fallbackBox.bg)
        case .selected:
            return draftTheme.colors.ui["Panel.Text.Selected"]
                ?? ThemeColorPairDTO(fg: "#FFFF55", bg: fallbackBox.bg)
        case .cursor:
            return draftTheme.colors.ui["Panel.Cursor"]
                ?? ThemeColorPairDTO(fg: "#000000", bg: "#00AAAA")
        case .selectedCursor:
            return draftTheme.colors.ui["Panel.Cursor.Selected"]
                ?? ThemeColorPairDTO(fg: "#FFFF55", bg: "#00AAAA")
        }
    }

    private func defaultRuleColors(for state: HighlightRuleState) -> ThemeColorPairDTO {
        let fallback = fallbackPanelColors(for: state)
        guard let baseRule = draftTheme.highlights.rules.first(where: { $0.isDefaultRule }) else {
            return fallback
        }
        return ThemeColorPairDTO(
            fg: baseRule.fgHex(target: .file, state: state) ?? fallback.fg,
            bg: baseRule.bgHex(target: .file, state: state) ?? fallback.bg
        )
    }

    private func inheritedSlotColors(
        rule: HighlightRuleDTO,
        target: HighlightRuleTarget,
        state: HighlightRuleState
    ) -> ThemeColorPairDTO {
        let base = rule.isDefaultRule ? fallbackPanelColors(for: state) : defaultRuleColors(for: state)
        if target == .mark {
            let fileFg = rule.fgHex(target: .file, state: state) ?? base.fg
            let fileBg = rule.bgHex(target: .file, state: state) ?? base.bg
            return ThemeColorPairDTO(fg: fileFg, bg: fileBg)
        }
        return base
    }

    private func resolveHighlightPreview(
        rule: HighlightRuleDTO,
        target: HighlightRuleTarget,
        state: HighlightRuleState
    ) -> ResolvedHighlightPreview {
        let base = inheritedSlotColors(rule: rule, target: target, state: state)
        let rawFg = rule.fgHex(target: target, state: state) ?? base.fg
        let rawBg = rule.bgHex(target: target, state: state) ?? base.bg
        let style = rule.slotStyle(target: target, state: state)
        if style.inverse {
            return ResolvedHighlightPreview(fg: rawBg, bg: rawFg, style: style)
        }
        return ResolvedHighlightPreview(fg: rawFg, bg: rawBg, style: style)
    }

    private func highlightSampleCell(text: String, resolved: ResolvedHighlightPreview) -> some View {
        Text(" \(text) ")
            .font(.system(size: 11, weight: resolved.style.bold ? .bold : .regular, design: .monospaced))
            .underline(resolved.style.underline)
            .strikethrough(resolved.style.strikeout)
            .lineLimit(1)
            .padding(.horizontal, 6)
            .padding(.vertical, 3)
            .frame(maxWidth: .infinity)
            .foregroundStyle(Color(f9Hex: resolved.fg))
            .background(Color(f9Hex: resolved.bg))
            .clipShape(RoundedRectangle(cornerRadius: 3))
            .overlay(
                RoundedRectangle(cornerRadius: 3)
                    .stroke(Color(nsColor: .separatorColor), lineWidth: 0.5)
            )
    }

    // MARK: - Helpers & Commits

    private func updateColor(role: String, isSyntax: Bool, fg: String, bg: String) {
        let pair = ThemeColorPairDTO(fg: fg, bg: bg)
        if isSyntax {
            draftTheme.colors.syntax[role] = pair
        } else {
            draftTheme.colors.ui[role] = pair
        }
        triggerLivePreview()
    }

    private var editedDraft: ThemeDraftDTO {
        get {
            themeDrafts[editedSlot]
                ?? ThemeDraftDTO(theme: bridge.snapshot!.active_theme, source_name: bridge.snapshot!.theme_source)
        }
        nonmutating set { themeDrafts[editedSlot] = newValue }
    }

    private var draftTheme: ThemeSpecDTO {
        get { editedDraft.theme }
        nonmutating set { editedDraft.theme = newValue }
    }

    private var sourceThemeName: String { editedDraft.source_name }

    private var selectedThemeName: String { draftSettings.interface[themeFor: editedSlot] }

    private func triggerLivePreview() {
        _ = bridge.previewTheme(draftTheme, for: editedSlot)
    }

    private func chooseTheme(_ name: String, for slot: ThemeSlotDTO) {
        guard name != draftSettings.interface[themeFor: slot],
              let loaded = bridge.loadTheme(name: name, for: slot) else { return }
        themeDrafts[slot] = loaded
        draftSettings.interface[themeFor: slot] = name
        _ = editTheme(for: slot)
    }

    /// Shows the slot's theme in the console and in the editor below, with its unsaved changes.
    private func editTheme(for slot: ThemeSlotDTO) -> Bool {
        if themeDrafts[slot] == nil {
            guard let loaded = bridge.loadTheme(name: draftSettings.interface[themeFor: slot], for: slot)
                    ?? bridge.loadTheme(name: "F9 Classic", for: slot) else {
                themeBanner = "Could not load '\(draftSettings.interface[themeFor: slot])'"
                return false
            }
            themeDrafts[slot] = loaded
            draftSettings.interface[themeFor: slot] = loaded.theme.manifest.name
        }
        editedSlot = slot
        selectedHighlightIndex = draftTheme.highlights.rules.isEmpty ? nil : 0
        triggerLivePreview()
        themeBanner = "Previewing '\(selectedThemeName)'"
        return true
    }

    private func saveCustomTheme(named name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        var exported = draftTheme
        exported.manifest.name = trimmed
        if bridge.saveUserTheme(exported, for: editedSlot, sourceThemeName: selectedThemeName) {
            editedDraft = ThemeDraftDTO(theme: exported, source_name: trimmed)
            draftSettings.interface[themeFor: editedSlot] = trimmed
            saveActiveTheme()
        } else {
            themeBanner = "Failed to save theme '\(trimmed)'"
        }
    }

    private func showCommittedTheme() {
        guard let snap = bridge.snapshot else { return }
        themeDrafts = [
            snap.theme_slot: ThemeDraftDTO(theme: snap.active_theme, source_name: snap.theme_source)
        ]
        editedSlot = snap.theme_slot
        selectedHighlightIndex = snap.active_theme.highlights.rules.isEmpty ? nil : 0
        draftSettings.interface.copyAppearance(from: snap.settings.interface)
    }

    private func saveActiveTheme() {
        guard var settings = bridge.snapshot?.settings else { return }
        settings.interface.copyAppearance(from: draftSettings.interface)
        let slot = editedSlot
        if bridge.commitSettings(settings) {
            showCommittedTheme()
            themeBanner = "Saved '\(draftSettings.interface[themeFor: slot])'"
        } else {
            themeBanner = bridge.statusMessage
        }
    }

    private func commitAll() -> Bool {
        guard bridge.commitSettings(draftSettings) else {
            themeBanner = bridge.statusMessage
            return false
        }
        showCommittedTheme()
        themeBanner = ""
        return bridge.commitAssociations(draftAssociations)
    }

    private func optionalStringBinding(_ binding: Binding<String?>) -> Binding<String> {
        Binding(
            get: { binding.wrappedValue ?? "" },
            set: { newVal in
                binding.wrappedValue = newVal.isEmpty ? nil : newVal
            }
        )
    }
}

final class F9SettingsWindowController: NSObject, NSWindowDelegate {
    private var window: NSWindow?
    private weak var bridge: F9ConfigBridge?

    func show(bridge: F9ConfigBridge, initialTab: F9SettingsTab = .system) {
        self.bridge = bridge
        bridge.reload(includeThemes: initialTab == .themes)
        guard bridge.snapshot != nil else { return }
        let hosting = NSHostingController(
            rootView: F9SettingsRootView(bridge: bridge, initialTab: initialTab) { [weak self] in
                self?.window?.close()
            }
        )
        if let existing = window {
            existing.contentViewController = hosting
            existing.makeKeyAndOrderFront(nil)
            return
        }
        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 880, height: 620),
            styleMask: [.titled, .closable, .resizable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        win.minSize = NSSize(width: 780, height: 540)
        win.title = "F9 Settings"
        win.tabbingMode = .disallowed
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.contentViewController = hosting
        win.center()
        win.makeKeyAndOrderFront(nil)
        self.window = win
    }

    func windowWillClose(_ notification: Notification) {
        bridge?.revertThemePreview()
    }
}

private struct HighlightRuleSheetContext: Identifiable {
    let id = UUID()
    let ruleIndex: Int
    let isNew: Bool
    let rule: HighlightRuleDTO
}

private enum TriStateAttr {
    case include
    case ignore
    case exclude

    var next: TriStateAttr {
        switch self {
        case .ignore: return .include
        case .include: return .exclude
        case .exclude: return .ignore
        }
    }

    var symbol: String {
        switch self {
        case .include: return "checkmark.square.fill"
        case .ignore: return "minus.square"
        case .exclude: return "xmark.square"
        }
    }

    var tint: Color {
        switch self {
        case .include: return .accentColor
        case .ignore: return .secondary
        case .exclude: return .red
        }
    }
}

private struct HighlightAttrSpec: Identifiable {
    let id: UInt32
    let label: String
    var bit: UInt32 { id }
}

private let kHighlightAttrSpecs: [HighlightAttrSpec] = [
    HighlightAttrSpec(id: 0x0000_0010, label: "Folder"),
    HighlightAttrSpec(id: 0x0000_0002, label: "Hidden"),
    HighlightAttrSpec(id: 0x0000_0004, label: "System"),
    HighlightAttrSpec(id: 0x0000_0001, label: "Read-only"),
    HighlightAttrSpec(id: 0x0040_0000, label: "Executable"),
    HighlightAttrSpec(id: 0x0000_0400, label: "Symlink"),
    HighlightAttrSpec(id: 0x0020_0000, label: "Broken"),
    HighlightAttrSpec(id: 0x0800_0000, label: "Hardlinks"),
]

private struct HighlightRuleCriteriaSheet: View {
    @State private var rule: HighlightRuleDTO
    let isNew: Bool
    let onSave: (HighlightRuleDTO) -> Void
    let onCancel: () -> Void

    init(
        initialRule: HighlightRuleDTO,
        isNew: Bool,
        onSave: @escaping (HighlightRuleDTO) -> Void,
        onCancel: @escaping () -> Void
    ) {
        self._rule = State(initialValue: initialRule)
        self.isNew = isNew
        self.onSave = onSave
        self.onCancel = onCancel
    }

    private func attrState(for bit: UInt32) -> TriStateAttr {
        if (rule.include_attributes & bit) != 0 {
            return .include
        }
        if (rule.exclude_attributes & bit) != 0 {
            return .exclude
        }
        return .ignore
    }

    private func cycleAttr(_ bit: UInt32) {
        let next = attrState(for: bit).next
        rule.include_attributes &= ~bit
        rule.exclude_attributes &= ~bit
        switch next {
        case .include:
            rule.include_attributes |= bit
        case .exclude:
            rule.exclude_attributes |= bit
        case .ignore:
            break
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(isNew ? "Add Highlighting Rule" : "Edit Highlighting Rule")
                .font(.headline)

            Form {
                Section("General") {
                    TextField("Name", text: $rule.name)
                    Toggle("Enabled", isOn: $rule.enabled)
                    Toggle("Continue processing subsequent rules", isOn: $rule.continue_processing)
                }

                Section("File Mask") {
                    Toggle("Match file mask", isOn: Binding(
                        get: { !rule.ignore_mask },
                        set: { rule.ignore_mask = !$0 }
                    ))
                    TextField("Mask (e.g. *, *.rs, <src>, <arc>, *|..)", text: $rule.mask)
                        .font(.system(size: 12, design: .monospaced))
                        .disabled(rule.ignore_mask)
                    Toggle("Ignore case", isOn: $rule.mask_ignore_case)
                        .disabled(rule.ignore_mask)
                }

                Section("Size Bounds") {
                    Toggle("Filter by file size", isOn: $rule.use_size)
                    HStack(spacing: 12) {
                        TextField("≥ (e.g. 1M)", text: $rule.size_above)
                            .disabled(!rule.use_size)
                        TextField("≤ (e.g. 100M)", text: $rule.size_below)
                            .disabled(!rule.use_size)
                    }
                }

                Section("Attributes (click to cycle: ✓ Include · – Ignore · ✕ Exclude)") {
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), alignment: .leading), count: 4), spacing: 8) {
                        ForEach(kHighlightAttrSpecs) { spec in
                            let st = attrState(for: spec.bit)
                            Button {
                                cycleAttr(spec.bit)
                            } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: st.symbol)
                                        .foregroundStyle(st.tint)
                                    Text(spec.label)
                                        .font(.caption)
                                }
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }

                Section("Mark & Indentation") {
                    HStack(spacing: 12) {
                        TextField("Mark Glyph", text: Binding(
                            get: { rule.mark },
                            set: { rule.mark = String($0.prefix(8)) }
                        ))
                        .font(.system(size: 12, design: .monospaced))
                        .frame(width: 120)

                        Stepper(
                            "Indent: \(rule.indent)",
                            value: Binding(
                                get: { Int(rule.indent) },
                                set: { rule.indent = UInt8(max(0, min(8, $0))) }
                            ),
                            in: 0...8
                        )
                    }
                    Toggle("Inherit mark from earlier rules", isOn: $rule.mark_inherit)
                    Toggle("Append to inherited mark", isOn: $rule.mark_add)
                        .disabled(!rule.mark_inherit)
                }
            }
            .formStyle(.grouped)

            if rule.isDefaultRule {
                Text("The name 'Default' is reserved for the base highlighting rule.")
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            HStack {
                Spacer()
                Button("Cancel") {
                    onCancel()
                }
                .keyboardShortcut(.cancelAction)
                Button("OK") {
                    onSave(rule)
                }
                .disabled(rule.isDefaultRule)
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(16)
        .frame(width: 520, height: 540)
    }
}

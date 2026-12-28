import AppKit
import SwiftUI

// MARK: - SSH configuration

private struct SshResolved: Decodable, Sendable {
    let host_name: String
    let user: String
    let port: UInt16
    let through_proxy: Bool
}

/// Reads JSON the SSH calls write; both block, so call this off the main thread.
private nonisolated func sshJson<Value: Decodable>(
    _ type: Value.Type,
    _ query: (UnsafeMutablePointer<UInt8>?, Int) -> Int
) -> Value? {
    var buffer = [UInt8](repeating: 0, count: 64 * 1024)
    let written = buffer.withUnsafeMutableBufferPointer { ptr in
        query(ptr.baseAddress, ptr.count)
    }
    guard written > 0 else { return nil }
    return try? JSONDecoder().decode(type, from: Data(buffer.prefix(written)))
}

/// A host field that completes and lists the SSH configuration's aliases.
private struct SshHostField: NSViewRepresentable {
    @Binding var text: String
    let aliases: [String]

    func makeCoordinator() -> Coordinator { Coordinator(text: $text) }

    func makeNSView(context: Context) -> NSComboBox {
        let box = NSComboBox()
        box.completes = true
        box.usesSingleLineMode = true
        box.delegate = context.coordinator
        box.setAccessibilityLabel("Host")
        return box
    }

    func updateNSView(_ box: NSComboBox, context: Context) {
        context.coordinator.text = $text
        if box.objectValues as? [String] != aliases {
            box.removeAllItems()
            box.addItems(withObjectValues: aliases)
        }
        if box.stringValue != text {
            box.stringValue = text
        }
    }

    final class Coordinator: NSObject, NSComboBoxDelegate {
        var text: Binding<String>

        init(text: Binding<String>) {
            self.text = text
        }

        func controlTextDidChange(_ notification: Notification) {
            guard let box = notification.object as? NSComboBox else { return }
            text.wrappedValue = box.stringValue
        }

        func comboBoxSelectionDidChange(_ notification: Notification) {
            guard let box = notification.object as? NSComboBox,
                  let chosen = box.objectValueOfSelectedItem as? String else { return }
            text.wrappedValue = chosen
        }
    }
}

private struct SshQuery: Equatable, Sendable {
    let host: String
    let user: String
    let port: UInt16
}

// MARK: - SwiftUI Sites Manager (Keychain-Backed NetFS Credentials)

struct F9SitesManagerView: View {
    @ObservedObject var bridge: F9ConfigBridge
    let onClose: () -> Void

    @State private var draftSites: SitesFileDTO
    @State private var selectedIndex: Int?
    @State private var passwordInput: String = ""
    @State private var passwordModified: Bool = false
    @State private var statusNote: String = ""
    @State private var sshAliases: [String] = []
    @State private var sshResolved: SshResolved?

    init(bridge: F9ConfigBridge, onClose: @escaping () -> Void) {
        self.bridge = bridge
        self.onClose = onClose
        let initial = bridge.snapshot?.sites ?? SitesFileDTO(schema: 1, sites: [])
        self._draftSites = State(initialValue: initial)
        self._selectedIndex = State(initialValue: initial.sites.isEmpty ? nil : 0)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Saved NetFS Sites")
                        .font(.headline)
                    List(selection: $selectedIndex) {
                        ForEach(Array(draftSites.sites.enumerated()), id: \.offset) { idx, site in
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(site.name.isEmpty ? "(Unnamed Site)" : site.name)
                                        .fontWeight(.medium)
                                    Text("\(site.protocolKind.rawValue)://\(site.host)")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                if site.pinned {
                                    Image(systemName: "pin.fill")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .tag(idx)
                        }
                    }
                    .listStyle(.bordered)
                    .onChange(of: selectedIndex) { _, newIdx in
                        loadPasswordFromKeychain(for: newIdx)
                    }

                    HStack(spacing: 6) {
                        Button("+ Add") {
                            let idx = draftSites.sites.count + 1
                            let acct = "f9.site.site-\(idx)"
                            draftSites.sites.append(
                                NetFsSiteDTO(
                                    name: "New Site \(idx)",
                                    protocolKind: .sftp,
                                    host: "127.0.0.1",
                                    port: nil,
                                    username: nil,
                                    remote_path: "/",
                                    pinned: false,
                                    keychain_account: acct
                                )
                            )
                            selectedIndex = draftSites.sites.count - 1
                            passwordInput = ""
                            passwordModified = false
                        }
                        Button("Delete") {
                            if let idx = selectedIndex, draftSites.sites.indices.contains(idx) {
                                if let acct = draftSites.sites[idx].keychain_account, !acct.isEmpty {
                                    F9MacPlatform.keychainDelete(account: acct)
                                }
                                draftSites.sites.remove(at: idx)
                                selectedIndex = draftSites.sites.isEmpty ? nil : max(0, idx - 1)
                            }
                        }
                        .disabled(selectedIndex == nil)
                    }
                }
                .frame(width: 240)

                Divider()

                if let idx = selectedIndex, draftSites.sites.indices.contains(idx) {
                    Form {
                        Section("Connection") {
                            TextField("Site Name", text: $draftSites.sites[idx].name)
                            Picker("Protocol", selection: $draftSites.sites[idx].protocolKind) {
                                ForEach(NetFsProtocolDTO.allCases) { proto in
                                    Text(proto.displayName).tag(proto)
                                }
                            }
                            if draftSites.sites[idx].protocolKind == .sftp {
                                LabeledContent("Host or SSH alias") {
                                    SshHostField(text: $draftSites.sites[idx].host, aliases: sshAliases)
                                }
                                if let note = resolvedNote {
                                    Text(note)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            } else {
                                TextField("Host / Device Serial", text: $draftSites.sites[idx].host)
                            }
                            TextField(
                                "Port (optional)",
                                text: optionalPortBinding($draftSites.sites[idx].port),
                                prompt: sshResolved.map { Text(verbatim: String($0.port)) }
                            )
                            TextField("Remote Path", text: $draftSites.sites[idx].remote_path)
                            Toggle("Pin to Change Location menu", isOn: $draftSites.sites[idx].pinned)
                        }
                        Section("Credentials (macOS Keychain)") {
                            TextField(
                                "Username",
                                text: optionalStringBinding($draftSites.sites[idx].username),
                                prompt: sshResolved.map { Text(verbatim: $0.user) }
                            )
                            TextField("Keychain Account Key", text: optionalStringBinding($draftSites.sites[idx].keychain_account))
                            SecureField("Password (stored in Keychain only)", text: $passwordInput)
                                .onChange(of: passwordInput) { _, _ in
                                    passwordModified = true
                                }
                            HStack {
                                Button("Save Secret to Keychain") {
                                    storePasswordInKeychain(for: idx)
                                }
                                Button("Clear Secret") {
                                    if let acct = draftSites.sites[idx].keychain_account, !acct.isEmpty {
                                        F9MacPlatform.keychainDelete(account: acct)
                                        passwordInput = ""
                                        passwordModified = false
                                        statusNote = "Removed secret from Keychain"
                                    }
                                }
                            }
                        }
                    }
                    .formStyle(.grouped)
                } else {
                    Text("Add or select a saved SFTP, FTP/FTPS, WebDAV, ADB, or File site.")
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .padding(14)

            Divider()

            HStack {
                if !statusNote.isEmpty {
                    Text(statusNote)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Connect") {
                    saveAll()
                    if let idx = selectedIndex, draftSites.sites.indices.contains(idx) {
                        let name = draftSites.sites[idx].name
                        if bridge.connectSite(named: name) {
                            onClose()
                        } else {
                            statusNote = bridge.statusMessage
                        }
                    }
                }
                .disabled(selectedIndex == nil)

                Button("Cancel") {
                    onClose()
                }
                .keyboardShortcut(.cancelAction)

                Button("Save") {
                    saveAll()
                    onClose()
                }
                .keyboardShortcut(.defaultAction)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
        }
        .frame(minWidth: 720, minHeight: 460)
        .onAppear {
            loadPasswordFromKeychain(for: selectedIndex)
        }
        .task {
            sshAliases = await Task.detached {
                sshJson([String].self) { f9_netfs_ssh_aliases_json($0, $1) } ?? []
            }.value
        }
        .task(id: sshQuery) {
            await resolveSsh(sshQuery)
        }
    }

    /// What the selected site asks the SSH configuration about, if it is an SFTP site.
    private var sshQuery: SshQuery? {
        guard let idx = selectedIndex, draftSites.sites.indices.contains(idx) else { return nil }
        let site = draftSites.sites[idx]
        guard site.protocolKind == .sftp, !site.host.isEmpty else { return nil }
        return SshQuery(host: site.host, user: site.username ?? "", port: site.port ?? 0)
    }

    private var resolvedNote: String? {
        sshResolved.map {
            "Connects to \($0.user)@\($0.host_name):\($0.port)"
                + ($0.through_proxy ? " through a proxy" : "")
        }
    }

    private func resolveSsh(_ query: SshQuery?) async {
        sshResolved = nil
        guard let query else { return }
        // Typing replaces this task, so `ssh` runs only for a settled value.
        try? await Task.sleep(for: .milliseconds(400))
        guard !Task.isCancelled else { return }
        let resolved = await Task.detached { () -> SshResolved? in
            query.host.withCString { host in
                query.user.withCString { user in
                    sshJson(SshResolved.self) {
                        f9_netfs_ssh_resolve_json(host, user, query.port, $0, $1)
                    }
                }
            }
        }.value
        guard !Task.isCancelled else { return }
        sshResolved = resolved
    }

    private func loadPasswordFromKeychain(for index: Int?) {
        passwordModified = false
        guard let idx = index,
              draftSites.sites.indices.contains(idx),
              let acct = draftSites.sites[idx].keychain_account,
              !acct.isEmpty else {
            passwordInput = ""
            return
        }
        passwordInput = F9MacPlatform.keychainRead(account: acct) ?? ""
    }

    private func storePasswordInKeychain(for idx: Int) {
        guard draftSites.sites.indices.contains(idx) else { return }
        let acct = (draftSites.sites[idx].keychain_account ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveAccount = acct.isEmpty ? "f9.site.\(draftSites.sites[idx].name)" : acct
        draftSites.sites[idx].keychain_account = effectiveAccount
        if passwordInput.isEmpty {
            F9MacPlatform.keychainDelete(account: effectiveAccount)
            statusNote = "Cleared Keychain secret for '\(effectiveAccount)'"
        } else {
            let status = F9MacPlatform.keychainStore(account: effectiveAccount, secret: passwordInput)
            statusNote = status == errSecSuccess
                ? "Saved secret to macOS Keychain ('\(effectiveAccount)')"
                : "Keychain store status: \(status)"
        }
        passwordModified = false
    }

    private func saveAll() {
        if passwordModified, let idx = selectedIndex {
            storePasswordInKeychain(for: idx)
        }
        _ = bridge.commitSites(draftSites)
    }

    private func optionalStringBinding(_ binding: Binding<String?>) -> Binding<String> {
        Binding(
            get: { binding.wrappedValue ?? "" },
            set: { binding.wrappedValue = $0.isEmpty ? nil : $0 }
        )
    }

    private func optionalPortBinding(_ binding: Binding<UInt16?>) -> Binding<String> {
        Binding(
            get: { binding.wrappedValue.map(String.init) ?? "" },
            set: { text in
                let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                binding.wrappedValue = UInt16(trimmed)
            }
        )
    }
}

final class F9SitesWindowController {
    private var window: NSWindow?

    func show(bridge: F9ConfigBridge) {
        bridge.reload()
        let hosting = NSHostingController(
            rootView: F9SitesManagerView(bridge: bridge) { [weak self] in
                self?.window?.close()
            }
        )
        if let existing = window {
            existing.contentViewController = hosting
            existing.makeKeyAndOrderFront(nil)
            return
        }
        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 740, height: 480),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "F9 Sites"
        win.tabbingMode = .disallowed
        win.isReleasedWhenClosed = false
        win.contentViewController = hosting
        win.center()
        win.makeKeyAndOrderFront(nil)
        self.window = win
    }
}

// MARK: - SwiftUI User Menu Builder

struct F9UserMenuBuilderView: View {
    @ObservedObject var bridge: F9ConfigBridge
    let onClose: () -> Void

    @State private var draftMenu: UserMenuFileDTO
    @State private var selectedIndex: Int?

    init(bridge: F9ConfigBridge, onClose: @escaping () -> Void) {
        self.bridge = bridge
        self.onClose = onClose
        let initial = bridge.snapshot?.user_menu ?? UserMenuFileDTO(schema: 1, items: [])
        self._draftMenu = State(initialValue: initial)
        self._selectedIndex = State(initialValue: initial.items.isEmpty ? nil : 0)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 8) {
                    Text("User Menu Entries (F2)")
                        .font(.headline)
                    List(selection: $selectedIndex) {
                        ForEach(Array(draftMenu.items.enumerated()), id: \.offset) { idx, item in
                            HStack {
                                if let hk = item.hotkey, !hk.isEmpty {
                                    Text("[\(hk)]")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(.secondary)
                                }
                                Text(item.label.isEmpty ? "(Untitled)" : item.label)
                            }
                            .tag(idx)
                        }
                    }
                    .listStyle(.bordered)
                    HStack(spacing: 6) {
                        Button("+") {
                            draftMenu.items.append(
                                UserMenuItemDTO(
                                    label: "New Command",
                                    hotkey: nil,
                                    command: "echo !.!",
                                    f9_command: nil,
                                    children: []
                                )
                            )
                            selectedIndex = draftMenu.items.count - 1
                        }
                        Button("−") {
                            if let idx = selectedIndex, draftMenu.items.indices.contains(idx) {
                                draftMenu.items.remove(at: idx)
                                selectedIndex = draftMenu.items.isEmpty ? nil : max(0, idx - 1)
                            }
                        }
                        .disabled(selectedIndex == nil)
                        Button("Up") {
                            if let idx = selectedIndex, idx > 0 {
                                draftMenu.items.swapAt(idx, idx - 1)
                                selectedIndex = idx - 1
                            }
                        }
                        .disabled((selectedIndex ?? 0) == 0)
                        Button("Down") {
                            if let idx = selectedIndex, idx + 1 < draftMenu.items.count {
                                draftMenu.items.swapAt(idx, idx + 1)
                                selectedIndex = idx + 1
                            }
                        }
                        .disabled(selectedIndex == nil || (selectedIndex ?? 0) + 1 >= draftMenu.items.count)
                    }
                }
                .frame(width: 230)

                Divider()

                if let idx = selectedIndex, draftMenu.items.indices.contains(idx) {
                    Form {
                        Section("Entry") {
                            TextField("Label", text: $draftMenu.items[idx].label)
                            TextField("Hotkey (single char)", text: hotkeyBinding($draftMenu.items[idx].hotkey))
                        }
                        Section("Action") {
                            TextField("Shell Command", text: optionalStringBinding($draftMenu.items[idx].command))
                            TextField("Built-in F9 Command ID", text: optionalStringBinding($draftMenu.items[idx].f9_command))
                        }
                        Section("Available Macros") {
                            Text("!.! focused filename · !& selected filenames · !p active dir · !P opposite dir")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .formStyle(.grouped)
                } else {
                    Text("Select or add a User Menu entry.")
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .padding(14)

            Divider()

            HStack {
                Spacer()
                Button("Cancel") {
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
                Button("Save") {
                    _ = bridge.commitUserMenu(draftMenu)
                    onClose()
                }
                .keyboardShortcut(.defaultAction)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
        }
        .frame(minWidth: 680, minHeight: 420)
    }

    private func optionalStringBinding(_ binding: Binding<String?>) -> Binding<String> {
        Binding(
            get: { binding.wrappedValue ?? "" },
            set: { binding.wrappedValue = $0.isEmpty ? nil : $0 }
        )
    }

    private func hotkeyBinding(_ binding: Binding<String?>) -> Binding<String> {
        Binding(
            get: { binding.wrappedValue ?? "" },
            set: { val in
                if let first = val.trimmingCharacters(in: .whitespacesAndNewlines).first {
                    binding.wrappedValue = String(first)
                } else {
                    binding.wrappedValue = nil
                }
            }
        )
    }
}

final class F9UserMenuWindowController {
    private var window: NSWindow?

    func show(bridge: F9ConfigBridge) {
        bridge.reload()
        let hosting = NSHostingController(
            rootView: F9UserMenuBuilderView(bridge: bridge) { [weak self] in
                self?.window?.close()
            }
        )
        if let existing = window {
            existing.contentViewController = hosting
            existing.makeKeyAndOrderFront(nil)
            return
        }
        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 700, height: 440),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "F9 User Menu"
        win.tabbingMode = .disallowed
        win.isReleasedWhenClosed = false
        win.contentViewController = hosting
        win.center()
        win.makeKeyAndOrderFront(nil)
        self.window = win
    }
}

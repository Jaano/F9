import AppKit
import SwiftUI

/// Native SwiftUI **About F9** window, matching F9's diagnostic details layout.
struct F9AboutView: View {
    let about: AboutInfoDTO
    let onClose: () -> Void
    @State private var copiedBanner = false

    private var formattedDetails: String {
        var lines: [String] = [
            "F9 Version: \(about.version) (\(about.architecture))",
            "macOS: \(F9MacPlatform.osVersionSummary())",
            "Active Theme: \(about.active_theme) (\(about.theme_count) available)",
            "Config Dir: \(about.profile_config_dir)",
            "Cache Dir: \(about.profile_cache_dir)",
            "",
            "Statically Compiled Modules (\(about.modules.count)):",
        ]
        for mod in about.modules {
            lines.append("  • \(mod.id) [\(mod.class)]")
        }
        return lines.joined(separator: "\n")
    }

    private var copyright: String {
        Bundle.main.object(forInfoDictionaryKey: "NSHumanReadableCopyright") as? String ?? ""
    }

    private func openDocument(_ name: String) {
        guard let document = Bundle.main.url(forResource: name, withExtension: nil),
              let editor = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.TextEdit") else {
            NSSound.beep()
            return
        }
        NSWorkspace.shared.open([document], withApplicationAt: editor, configuration: NSWorkspace.OpenConfiguration())
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 14) {
                Image(nsImage: NSApp?.applicationIconImage ?? NSImage(systemSymbolName: "folder.fill", accessibilityDescription: "F9") ?? NSImage())
                    .resizable()
                    .frame(width: 64, height: 64)
                VStack(alignment: .leading, spacing: 3) {
                    Text("F9")
                        .font(.system(size: 24, weight: .semibold))
                    Text("Version \(about.version) (\(about.architecture))")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                    Text("Dual-panel macOS file manager · Rust Core + Static Swift Shell")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Text(copyright)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }

            ScrollView {
                Text(formattedDetails)
                    .font(.system(size: 12, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(10)
            }
            .background(Color(nsColor: .textBackgroundColor))
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .stroke(Color(nsColor: .separatorColor), lineWidth: 1)
            )
            .clipShape(RoundedRectangle(cornerRadius: 6))

            HStack {
                Button("License") {
                    openDocument("LICENSE")
                }
                Button("Third-Party Licenses") {
                    openDocument("THIRD_PARTY_LICENSES.txt")
                }
                if copiedBanner {
                    Text("Details copied to clipboard")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Copy Details") {
                    _ = F9MacPlatform.setClipboardText(formattedDetails)
                    copiedBanner = true
                }
                Button("Done") {
                    onClose()
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(minWidth: 580, minHeight: 370)
    }
}

final class F9AboutWindowController {
    private var window: NSWindow?

    func show(bridge: F9ConfigBridge) {
        guard let about = bridge.loadAbout() else { return }
        let hosting = NSHostingController(
            rootView: F9AboutView(about: about) { [weak self] in
                self?.window?.close()
            }
        )
        if let existing = window {
            existing.contentViewController = hosting
            existing.makeKeyAndOrderFront(nil)
            return
        }
        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 600, height: 410),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "About F9"
        win.tabbingMode = .disallowed
        win.isReleasedWhenClosed = false
        win.contentViewController = hosting
        win.center()
        win.makeKeyAndOrderFront(nil)
        self.window = win
    }
}

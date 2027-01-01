# F9

A fast, keyboard-first dual-panel file manager for macOS, built with a Rust core and a native Swift shell. It runs on Intel and Apple Silicon Macs.

## Features

- **Panels**: file list, folder tree, info and quick view, with batch rename, file search and folder comparison
- **Viewer and editor**: syntax highlighting, Git change markers, hex mode, large files, and side-by-side diff and merge
- **Terminal**: built in, with 24-bit color
- **Archives**: browse, create and extract `.zip`, `.tar`, `.tar.gz`, `.tar.zst` and `.7z`
- **Remote files**: SFTP, SCP, FTP, FTPS, WebDAV and Android devices over ADB, with passwords in the macOS Keychain
- **Task manager**: list, inspect and end processes
- **Themes**: six bundled themes, a built-in theme editor, and separate themes for macOS light and dark mode
  - NU8
  - F9 Classic
  - F9 Gold
  - Remodernized
  - Remodernized Dark
  - NC Classic

F9 does not support VoiceOver yet.

## Install

Requires macOS 14 or later. Download the `.dmg` for your Mac from the [Releases page](https://github.com/Jaano/F9/releases):

- `arm64` for Apple Silicon
- `x86_64` for Intel

Open it and drag `f9.app` to **Applications**.

### First launch

> [!IMPORTANT]
> F9 is not notarized yet: Apple has not checked it for malware, and macOS blocks it the first time you open it. Allow it only if you downloaded it from the Releases page above.

1. Open F9. When macOS says that it cannot verify the app, click **Done**, not **Move to Trash**.
2. Go to **System Settings > Privacy & Security** and scroll down to **Security**.
3. Next to the message about F9, click **Open Anyway** and confirm. macOS may ask for your password.

You need to do this once for each version you download. On macOS 14 you can also Control-click `f9.app` and choose **Open**.

If there is no **Open Anyway** button, remove the download mark in Terminal and open F9 again. This skips the macOS check for F9 only:

```bash
xattr -dr com.apple.quarantine /Applications/f9.app
```

To check that a download is complete and unchanged, put `SHA256SUMS.txt` from the same release next to it and run this in that folder:

```bash
shasum -a 256 --ignore-missing -c SHA256SUMS.txt
```

### Until F9 is notarized

- **Unknown developer.** The app is not signed with an Apple developer certificate, so macOS cannot show who made it.
- **Permissions after an update.** macOS can treat a new version as a different app. You may have to allow Full Disk Access again, and macOS may ask before F9 can read passwords it saved in the Keychain. If Full Disk Access is on but does not work, remove F9 from the list and add it again.
- **Administrator access.** The helper that runs as root recognizes F9 by its process only, not by a developer signature.
- **Managed Macs.** A company or school can block apps that are not notarized.

You can also [build F9 yourself](#build). macOS does not block an app that was built on the same Mac.

## Build

You need:

- macOS 14 or later
- Rust 1.95 or later
- Xcode Command Line Tools

```bash
# Debug build: target/debug/f9.app
./scripts/build-app.sh

# Release build with a .dmg: target/release/
./scripts/build-app.sh --release --dmg
```

The script signs the app for local use. To use your own certificate, set `F9_CODESIGN_IDENTITY` to its name.

To build for the other architecture, install its Rust target with `rustup target add` and pass `--arch arm64` or `--arch x86_64`.

Run the tests with:

```bash
cargo test --workspace
```

## Use

```bash
f9 [left_dir] [right_dir]       # Panels
f9 -v <file>                    # Viewer
f9 -e [+line] <file>            # Editor
f9 -d <left_file> <right_file>  # Diff and merge
```

The program is inside the app, at `f9.app/Contents/MacOS/f9`. Settings are TOML files in `~/.config/f9/`; debug builds use `~/.config/f9-debug/`.

## Security

Administrator access is off until you turn it on in Settings. While it is active, the terminal in F9 runs as root.

Report security problems as GitHub issues. Issues are public, so leave out passwords, keys and working attack steps.

## License

F9 is licensed under [GPL-3.0-or-later](LICENSE). [ATTRIBUTION.md](ATTRIBUTION.md) credits third-party work, and [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) holds the license texts of all bundled libraries.

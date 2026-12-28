# F9

A fast, keyboard-first dual-panel file manager for macOS, built with a Rust core and a native Swift shell. It runs on Intel and Apple Silicon Macs.

## Features

- **Panels**: file list, folder tree, info and quick view, with batch rename, file search and folder comparison
- **Viewer and editor**: syntax highlighting, Git change markers, hex mode, large files, and side-by-side diff and merge
- **Terminal**: built in, with 24-bit color
- **Archives**: browse, create and extract `.zip`, `.tar`, `.tar.gz`, `.tar.zst` and `.7z`
- **Remote files**: SFTP, SCP, FTP, FTPS, WebDAV and Android devices over ADB, with passwords in the macOS Keychain
- **Task manager**: list, inspect and end processes
- **Themes**: NU8, F9 Classic, F9 Gold and Remodernized, with a built-in theme editor

F9 does not support VoiceOver yet.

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

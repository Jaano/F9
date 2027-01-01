#!/usr/bin/env bash

set -euo pipefail

trap 'printf "%s finished at: %s\n" "${0##*/}" "$(date "+%Y-%m-%d %H:%M:%S")"' EXIT

# Builds, signs and verifies f9.app, and optionally a .dmg, under target/.
# F9_CODESIGN_IDENTITY selects the signing certificate; the default is ad hoc signing.

ROOT="$(cd -P -- "$(dirname "${BASH_SOURCE[0]}")/.." >/dev/null && /bin/pwd -P)"
export PATH="$HOME/.cargo/bin:$PATH"

BUILD_DMG=0
RELEASE_BUILD=0
HOST_ARCH="$(uname -m)"
ARCH="$HOST_ARCH"

while [[ $# -gt 0 ]]; do
	case "$1" in
		--dmg)
			BUILD_DMG=1
			shift
			;;
		--release)
			RELEASE_BUILD=1
			shift
			;;
		--arch)
			if [[ $# -lt 2 ]]; then
				echo "Missing value for --arch (expected x86_64 or arm64)" >&2
				exit 2
			fi
			ARCH="$2"
			shift 2
			;;
		*)
			echo "Usage: $0 [--release] [--dmg] [--arch x86_64|arm64]" >&2
			exit 2
			;;
	esac
done

if [[ "$RELEASE_BUILD" == 1 ]]; then
	BUILD_TYPE=Release
	CARGO_PROFILE=release
	CARGO_PROFILE_FLAG="--release"
	SWIFT_FLAGS=(-O -whole-module-optimization -Xlinker -dead_strip)
else
	BUILD_TYPE=Debug
	CARGO_PROFILE=debug
	CARGO_PROFILE_FLAG=""
	SWIFT_FLAGS=(-Onone)
fi

JOBS="${F9_BUILD_JOBS:-$(sysctl -n hw.logicalcpu)}"
IDENTITY="${F9_CODESIGN_IDENTITY:--}"

case "$ARCH" in
	x86_64)
		RUST_TARGET="x86_64-apple-darwin"
		SWIFT_TARGET="x86_64-apple-macosx14.0"
		;;
	arm64|aarch64)
		ARCH="arm64"
		RUST_TARGET="aarch64-apple-darwin"
		SWIFT_TARGET="arm64-apple-macosx14.0"
		;;
	*)
		echo "Unsupported arch: $ARCH (expected x86_64 or arm64)" >&2
		exit 1
		;;
esac

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
if [[ "$ARCH" == "$HOST_ARCH" ]]; then
	# Native host build: omit --target so Cargo reuses target/<profile>/ directly
	# (100% shared with `cargo check`, `cargo test`, `cargo clippy`, and `cargo bench`).
	CARGO_TARGET_ARGS=()
	OUT_DIR="$TARGET_DIR/$CARGO_PROFILE"
else
	CARGO_TARGET_ARGS=(--target "$RUST_TARGET")
	OUT_DIR="$TARGET_DIR/$RUST_TARGET/$CARGO_PROFILE"
fi
SWIFT_WORK_DIR="$OUT_DIR/swift-build"
SWIFT_TMP_DIR="$SWIFT_WORK_DIR/tmp"
META_FILE="$SWIFT_WORK_DIR/.f9-build-meta"
APP="$OUT_DIR/f9.app"
APP_MACOS="$APP/Contents/MacOS"
APP_RESOURCES="$APP/Contents/Resources"

# Always assemble a fresh .app bundle so stale artifacts cannot survive incremental rebuilds
# (Cargo artifacts and Swift module cache inside target/<triple>/<profile> remain warm).
rm -rf "$APP"
mkdir -p "$SWIFT_TMP_DIR" "$APP_MACOS" "$APP_RESOURCES"

# Swift embeds the cache path in compiled modules, including its spelling on disk.
MODULE_CACHE_DIR="$(cd -- "$SWIFT_WORK_DIR" && /bin/pwd -P)/module-cache"
MODULE_CACHE_PATH_FILE="$MODULE_CACHE_DIR/.f9-module-cache-path"
if [[ ! -f "$MODULE_CACHE_PATH_FILE" || "$(< "$MODULE_CACHE_PATH_FILE")" != "$MODULE_CACHE_DIR" ]]; then
	rm -rf -- "$MODULE_CACHE_DIR"
	mkdir -p -- "$MODULE_CACHE_DIR"
	printf '%s\n' "$MODULE_CACHE_DIR" > "$MODULE_CACHE_PATH_FILE"
fi

{
	printf 'F9_SOURCE_ROOT=%s\n' "$ROOT"
	printf 'F9_CODESIGN_IDENTITY=%s\n' "$IDENTITY"
	printf 'F9_ARCH=%s\n' "$ARCH"
	printf 'F9_BUILD_TYPE=%s\n' "$BUILD_TYPE"
} > "$META_FILE"

printf 'Building Rust crates (f9-ffi, f9-sudo-helper) for %s (%s, %s jobs)...\n' \
	"$RUST_TARGET" "$BUILD_TYPE" "$JOBS"
MACOSX_DEPLOYMENT_TARGET=14.0 CARGO_TARGET_DIR="$TARGET_DIR" cargo build \
	--manifest-path "$ROOT/Cargo.toml" \
	-p f9-ffi \
	-p f9-sudo-helper \
	${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"} \
	-j "$JOBS" \
	$CARGO_PROFILE_FLAG

RUST_LIB="$OUT_DIR/libf9_ffi.a"
SUDO_BIN="$OUT_DIR/f9-sudo-helper"

if [[ ! -f "$RUST_LIB" ]]; then
	echo "Expected Rust staticlib not found at $RUST_LIB" >&2
	exit 1
fi

SDK_PATH="$(xcrun --sdk macosx --show-sdk-path)"
SWIFT_SOURCES=()
while IFS= read -r file; do
	SWIFT_SOURCES+=("$file")
done < <(find "$ROOT/macos" -name '*.swift' | sort)

if [[ ${#SWIFT_SOURCES[@]} -eq 0 ]]; then
	echo "No Swift sources found under $ROOT/macos" >&2
	exit 1
fi

printf 'Linking Swift shell with libf9_ffi.a (%s, %s)...\n' "$SWIFT_TARGET" "$BUILD_TYPE"
TMPDIR="$SWIFT_TMP_DIR" CLANG_MODULE_CACHE_PATH="$MODULE_CACHE_DIR" xcrun swiftc \
	-sdk "$SDK_PATH" \
	-target "$SWIFT_TARGET" \
	-module-cache-path "$MODULE_CACHE_DIR" \
	"${SWIFT_FLAGS[@]}" \
	-import-objc-header "$ROOT/crates/f9-ffi/include/f9_ffi.h" \
	"${SWIFT_SOURCES[@]}" \
	"$RUST_LIB" \
	-framework Cocoa \
	-framework SwiftUI \
	-framework CoreText \
	-framework CoreGraphics \
	-framework QuartzCore \
	-framework Security \
	-framework Network \
	-framework CoreServices \
	-framework UserNotifications \
	-o "$APP_MACOS/f9"

cp "$SUDO_BIN" "$APP_MACOS/f9_sudoapp"
chmod +x "$APP_MACOS/f9_sudoapp"
ln -sfn f9 "$APP_MACOS/f9edit"

if [[ "$RELEASE_BUILD" == 1 ]]; then
	strip -x "$APP_MACOS/f9"
	strip -x "$APP_MACOS/f9_sudoapp"
fi

# Verify self-contained dynamic linkage (zero Homebrew / OpenSSL / external .dylibs).
if otool -L "$APP_MACOS/f9" "$APP_MACOS/f9_sudoapp" \
	| grep -E '/opt/homebrew|/usr/local|libssl|libcrypto|libarchive|libssh2|libcurl'; then
	echo "Unexpected external dynamic library dependency detected in $APP_MACOS!" >&2
	exit 1
fi

VERSION="$(sed -nE 's/^version = "([^"]+)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
VERSION="${VERSION:-0.1.0}"
BUILD_NUMBER="${F9_BUILD_NUMBER:-1}"

cp "$ROOT/macos/F9MacShell/Info.plist" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD_NUMBER" "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

if [[ -f "$ROOT/artwork/f9.icns" ]]; then
	cp "$ROOT/artwork/f9.icns" "$APP_RESOURCES/f9.icns"
elif [[ "$RELEASE_BUILD" == 1 ]]; then
	echo "Missing app icon at $ROOT/artwork/f9.icns" >&2
	exit 1
fi

cp "$ROOT/LICENSE" "$ROOT/THIRD_PARTY_LICENSES.txt" "$APP_RESOURCES/"

if [[ -d "$ROOT/themes" ]]; then
	rm -rf "$APP_RESOURCES/Themes"
	mkdir -p "$APP_RESOURCES/Themes"
	cp -R "$ROOT/themes/." "$APP_RESOURCES/Themes/"
	find "$APP_RESOURCES/Themes" -name '.DS_Store' -delete
fi

# Sign inside-out (nested helper binary first, then enclosing app bundle; avoid deprecated --deep).
HELPER_SIGN_FLAGS=(--force --sign "$IDENTITY")
APP_SIGN_FLAGS=(--force --sign "$IDENTITY")
if [[ "$IDENTITY" != "-" && "$RELEASE_BUILD" == 1 ]]; then
	HELPER_SIGN_FLAGS+=(--options runtime)
	APP_SIGN_FLAGS+=(--options runtime)
	if [[ "${F9_CODESIGN_TIMESTAMP:-1}" == 1 ]]; then
		HELPER_SIGN_FLAGS+=(--timestamp)
		APP_SIGN_FLAGS+=(--timestamp)
	fi
	if [[ -f "$ROOT/macos/F9MacShell/f9.entitlements" ]]; then
		APP_SIGN_FLAGS+=(--entitlements "$ROOT/macos/F9MacShell/f9.entitlements")
	fi
fi

codesign "${HELPER_SIGN_FLAGS[@]}" --identifier space.rosin.f9.sudoapp "$APP_MACOS/f9_sudoapp"
codesign "${APP_SIGN_FLAGS[@]}" "$APP"
codesign --verify --deep --strict "$APP"
printf 'Signed %s app: %s\n' "$BUILD_TYPE" "$APP"

if [[ "$BUILD_DMG" == 1 ]]; then
	DMG_STAGE="$SWIFT_WORK_DIR/dmg-stage"
	DMG_PATH="$OUT_DIR/f9-${VERSION}-${ARCH}.dmg"
	rm -rf "$DMG_STAGE" "$DMG_PATH"
	mkdir -p "$DMG_STAGE"
	ditto "$APP" "$DMG_STAGE/f9.app"
	ln -s /Applications "$DMG_STAGE/Applications"
	hdiutil create -volname "F9" -srcfolder "$DMG_STAGE" -ov -format UDZO "$DMG_PATH" >/dev/null
	rm -rf "$DMG_STAGE"
	if [[ "$IDENTITY" != "-" && "$RELEASE_BUILD" == 1 ]]; then
		DMG_SIGN_FLAGS=(--force --sign "$IDENTITY")
		if [[ "${F9_CODESIGN_TIMESTAMP:-1}" == 1 ]]; then
			DMG_SIGN_FLAGS+=(--timestamp)
		fi
		codesign "${DMG_SIGN_FLAGS[@]}" "$DMG_PATH"
	fi
	printf 'Created %s DMG: %s\n' "$BUILD_TYPE" "$DMG_PATH"
fi

#!/bin/bash
# Builds, signs, notarizes and packages Folio for macOS as a disk image.
#
#   package-macos.sh [--version X.Y.Z] [--binary PATH] [--output-dir DIR] [--unsigned]
#
# Steps: build a universal binary -> assemble Folio.app -> sign (hardened
# runtime) -> notarize and staple the app -> build and sign the .dmg ->
# notarize and staple the .dmg -> Gatekeeper assessment -> SHA256SUMS.txt.
#
# A release build needs, from the environment (nothing is stored in the repo):
#   FOLIO_CODESIGN_IDENTITY  name or hash of a "Developer ID Application" identity in the keychain
#   FOLIO_NOTARY_PROFILE     keychain profile created with `xcrun notarytool store-credentials`
# Optional: FOLIO_BUNDLE_ID (default dev.folio.Folio), FOLIO_MIN_MACOS (default 13.0).
#
# --unsigned skips signing and notarization for local testing. Its outputs carry
# "-UNSIGNED" in the file name and must never be published.
# --binary uses an existing executable instead of running cargo; it must already
# be universal (arm64 + x86_64) for a release.
set -euo pipefail

script_directory="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repository_root="$(cd "$script_directory/../.." && pwd)"

version=""
binary_path=""
output_directory="$repository_root/target/packaging/macos"
unsigned=0
bundle_id="${FOLIO_BUNDLE_ID:-dev.folio.Folio}"
minimum_macos="${FOLIO_MIN_MACOS:-13.0}"

die() { echo "package-macos: $*" >&2; exit 1; }

# Echo each command before running it. Only names and paths are printed, never secrets.
run() { echo "+ $*"; "$@"; }

parse_arguments() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --version) [ $# -ge 2 ] || die "--version needs a value"; version="$2"; shift 2 ;;
            --binary) [ $# -ge 2 ] || die "--binary needs a path"; binary_path="$2"; shift 2 ;;
            --output-dir) [ $# -ge 2 ] || die "--output-dir needs a path"; output_directory="$2"; shift 2 ;;
            --unsigned) unsigned=1; shift ;;
            -h|--help) sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed '$d'; exit 0 ;;
            *) die "unknown option: $1" ;;
        esac
    done
}

workspace_version() {
    sed -n '/^\[workspace\.package\]/,/^\[/{s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p;}' "$repository_root/Cargo.toml" | head -n 1
}

validate_inputs() {
    [ -n "$version" ] || version="$(workspace_version)"
    echo "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || die "version must look like 1.2.3, got '$version'"
    case "$bundle_id" in ""|*[!A-Za-z0-9.-]*) die "invalid bundle identifier '$bundle_id'" ;; esac
    case "$minimum_macos" in ""|*[!0-9.]*) die "invalid minimum macOS version '$minimum_macos'" ;; esac
    if [ "$unsigned" -eq 0 ]; then
        [ -n "${FOLIO_CODESIGN_IDENTITY:-}" ] || die "set FOLIO_CODESIGN_IDENTITY (or pass --unsigned for a local build)"
        [ -n "${FOLIO_NOTARY_PROFILE:-}" ] || die "set FOLIO_NOTARY_PROFILE (or pass --unsigned for a local build)"
    fi
    [ "$(uname -s)" = "Darwin" ] || die "packaging needs macOS (codesign, hdiutil, notarytool)"
}

build_universal_binary() {
    if [ -n "$binary_path" ]; then
        [ -f "$binary_path" ] || die "binary not found: $binary_path"
        return
    fi
    (
        cd "$repository_root"
        export FOLIO_RELEASE_VERSION="$version"
        run cargo build --locked --release -p folio --target aarch64-apple-darwin
        run cargo build --locked --release -p folio --target x86_64-apple-darwin
    )
    mkdir -p "$output_directory/build"
    binary_path="$output_directory/build/folio-universal"
    run lipo -create -output "$binary_path" \
        "$repository_root/target/aarch64-apple-darwin/release/folio" \
        "$repository_root/target/x86_64-apple-darwin/release/folio"
}

assemble_app() {
    app_path="$output_directory/Folio.app"
    rm -rf "$app_path"
    mkdir -p "$app_path/Contents/MacOS" "$app_path/Contents/Resources"
    cp "$binary_path" "$app_path/Contents/MacOS/folio"
    chmod 755 "$app_path/Contents/MacOS/folio"
    sed -e "s|@BUNDLE_ID@|$bundle_id|g" -e "s|@VERSION@|$version|g" -e "s|@MIN_MACOS@|$minimum_macos|g" \
        "$script_directory/Info.plist.template" > "$app_path/Contents/Info.plist"
    run plutil -lint "$app_path/Contents/Info.plist"
    # Lets people undo the folder integration without the source tree.
    cp "$script_directory/register-folio.sh" "$app_path/Contents/Resources/register-folio.sh"
    cp "$repository_root/LICENSE" "$app_path/Contents/Resources/LICENSE"
}

sign_path() {
    run codesign --force --timestamp --options runtime --sign "$FOLIO_CODESIGN_IDENTITY" "$@"
}

# Submits a file to Apple's notary service and fails unless it is accepted.
notarize() {
    local file="$1" result
    result="$(run xcrun notarytool submit "$file" --keychain-profile "$FOLIO_NOTARY_PROFILE" --wait --output-format json)" \
        || die "notarytool could not submit $(basename "$file")"
    echo "$result"
    echo "$result" | grep -Eq '"status"[[:space:]]*:[[:space:]]*"Accepted"' \
        || die "notarization of $(basename "$file") was not accepted; inspect it with: xcrun notarytool log <submission id> --keychain-profile \"\$FOLIO_NOTARY_PROFILE\""
}

sign_and_notarize_app() {
    sign_path --entitlements "$script_directory/entitlements.plist" "$app_path"
    run codesign --verify --deep --strict --verbose=2 "$app_path"
    local archive="$output_directory/Folio-notarize.zip"
    rm -f "$archive"
    run ditto -c -k --keepParent "$app_path" "$archive"
    notarize "$archive"
    rm -f "$archive"
    run xcrun stapler staple "$app_path"
    run xcrun stapler validate "$app_path"
    run spctl --assess --type execute --verbose=2 "$app_path"
}

build_disk_image() {
    local staging="$output_directory/dmg-staging"
    rm -rf "$staging"
    mkdir -p "$staging"
    # ditto keeps the code signature, extended attributes and stapled ticket intact.
    run ditto "$app_path" "$staging/Folio.app"
    ln -s /Applications "$staging/Applications"
    rm -f "$dmg_path"
    run hdiutil create -volname "Folio" -srcfolder "$staging" -ov -format UDZO "$dmg_path"
    rm -rf "$staging"
}

sign_and_notarize_disk_image() {
    sign_path "$dmg_path"
    notarize "$dmg_path"
    run xcrun stapler staple "$dmg_path"
    run xcrun stapler validate "$dmg_path"
    run spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg_path"
}

write_checksums() {
    (
        cd "$output_directory"
        # Not through `run`: the command it prints would end up in the file.
        shasum -a 256 "$(basename "$dmg_path")" > "SHA256SUMS$suffix.txt"
    )
}

parse_arguments "$@"
validate_inputs
suffix=""
if [ "$unsigned" -eq 1 ]; then suffix="-UNSIGNED"; fi
mkdir -p "$output_directory"
dmg_path="$output_directory/Folio-$version-macos-universal$suffix.dmg"

build_universal_binary
assemble_app
if [ "$unsigned" -eq 0 ]; then sign_and_notarize_app; fi
build_disk_image
if [ "$unsigned" -eq 0 ]; then sign_and_notarize_disk_image; fi
write_checksums

echo
echo "Built $dmg_path"
if [ "$unsigned" -eq 1 ]; then echo "WARNING: UNSIGNED and not notarized; do not publish." >&2; fi

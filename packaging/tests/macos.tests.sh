#!/bin/bash
# Tests for packaging/macos. Every system tool (defaults, duti, codesign, xcrun,
# hdiutil, lsregister, ...) is replaced by a recording stub, so the tests run
# anywhere with bash, change nothing on the machine, and need no certificate.
#
#   bash packaging/tests/macos.tests.sh
set -uo pipefail

tests_directory="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
macos_directory="$(cd "$tests_directory/../macos" && pwd)"
register_script="$macos_directory/register-folio.sh"
package_script="$macos_directory/package-macos.sh"

passed=0
failed=0
failures=()
root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT

pass() { passed=$((passed + 1)); echo "  ok   $1"; }
fail() { failed=$((failed + 1)); failures+=("$1: $2"); echo "  FAIL $1: $2"; }

# check NAME COMMAND...: the test passes when the command succeeds.
check() { local name="$1"; shift; if "$@"; then pass "$name"; else fail "$name" "condition not met"; fi; }
log_has() { grep -Fq -- "$1" "$LOG"; }
log_lacks() { ! grep -Fq -- "$1" "$LOG"; }
log_line_of() { grep -nF -- "$1" "$LOG" | head -n 1 | cut -d: -f1; }
before() { local a b; a="$(log_line_of "$1")"; b="$(log_line_of "$2")"; [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ]; }

# Creates a fresh sandbox with stub tools. Sets HOME, LOG, STUBS, STATE_DIR, PATH and the FOLIO_* overrides.
new_sandbox() {
    sandbox="$(mktemp -d "$root/sandbox.XXXXXX")"
    STUBS="$sandbox/stubs"; STATE_DIR="$sandbox/stub-state"; LOG="$sandbox/calls.log"
    export HOME="$sandbox/home"
    mkdir -p "$STUBS" "$STATE_DIR" "$HOME"
    : > "$LOG"
    export LOG STATE_DIR
    export FOLIO_REGISTRATION_STATE="$sandbox/registration-state"
    export FOLIO_LSREGISTER="$STUBS/lsregister" FOLIO_PLISTBUDDY="$STUBS/PlistBuddy"
    unset FOLIO_CODESIGN_IDENTITY FOLIO_NOTARY_PROFILE FOLIO_BUNDLE_ID FOLIO_MIN_MACOS FAKE_UNAME FAKE_NOTARY_STATUS FAKE_FAIL_ON
    export PATH="$STUBS:/usr/bin:/bin"

    # Generic recorder: logs "name args" and fails when FAKE_FAIL_ON matches "name first-args".
    for tool in lsregister codesign hdiutil lipo ditto plutil spctl cargo ln shasum; do
        cat > "$STUBS/$tool" <<'STUB'
#!/bin/bash
tool="$(basename "$0")"
echo "$tool $*" >> "$LOG"
case "${FAKE_FAIL_ON:-}" in *"|$tool $1|"*) exit 1 ;; esac
# Real symlinks are unreliable under Git Bash on Windows, so `ln` only leaves a marker file.
if [ "$tool" = "shasum" ]; then echo "0000000000000000000000000000000000000000000000000000000000000000  ${@: -1}"; fi
if [ "$tool" = "ln" ]; then eval "out=\${$#}"; : > "$out"; fi
if [ "$tool" = "hdiutil" ]; then eval "out=\${$#}"; echo fake-dmg > "$out"; fi
if [ "$tool" = "ditto" ] && [ "$1" != "-c" ]; then cp -R "$1" "$2"; fi
if [ "$tool" = "ditto" ] && [ "$1" = "-c" ]; then eval "out=\${$#}"; echo fake-zip > "$out"; fi
exit 0
STUB
    done
    cat > "$STUBS/uname" <<'STUB'
#!/bin/bash
echo "${FAKE_UNAME:-Darwin}"
STUB
    cat > "$STUBS/PlistBuddy" <<'STUB'
#!/bin/bash
echo "PlistBuddy $*" >> "$LOG"
echo "${FAKE_BUNDLE_ID:-dev.folio.Folio}"
STUB
    cat > "$STUBS/defaults" <<'STUB'
#!/bin/bash
echo "defaults $*" >> "$LOG"
file="$STATE_DIR/NSFileViewer"
case "$1" in
    read) [ -f "$file" ] && cat "$file" || exit 1 ;;
    write) printf '%s' "$5" > "$file" ;;
    delete) rm -f "$file" ;;
esac
STUB
    cat > "$STUBS/duti" <<'STUB'
#!/bin/bash
echo "duti $*" >> "$LOG"
file="$STATE_DIR/folder-handler"
case "$1" in
    -d) printf '%s\n' "$(cat "$file" 2>/dev/null || echo com.apple.finder)" ;;
    -s) case "${FAKE_FAIL_ON:-}" in *"|duti -s|"*) [ "$2" = "dev.folio.Folio" ] && exit 1 ;; esac; printf '%s' "$2" > "$file" ;;
esac
STUB
    cat > "$STUBS/xcrun" <<'STUB'
#!/bin/bash
echo "xcrun $*" >> "$LOG"
if [ "$1" = "notarytool" ]; then
    echo "{\"id\": \"0000\", \"status\": \"${FAKE_NOTARY_STATUS:-Accepted}\"}"
fi
exit 0
STUB
    # A shell skips a file that is not executable and would run the real system
    # tool of the same name instead. Git Bash on Windows ignores the mode.
    chmod +x "$STUBS"/*
    # On macOS 27, the first process that runs a newly written script can get an
    # input/output error when it next writes to a file beside it. Use that up here,
    # so that it does not fail the first test.
    bash -c 'system="$(uname)"; echo "$system"' > "$sandbox/first-run" 2>/dev/null || true
    # A fake installed app.
    app="$sandbox/Applications/Folio.app"
    mkdir -p "$app/Contents/MacOS"
    echo '<plist/>' > "$app/Contents/Info.plist"
    : > "$app/Contents/MacOS/folio"
}

state_value() { grep "^$1=" "$FOLIO_REGISTRATION_STATE" | head -n 1 | cut -d= -f2-; }
viewer() { cat "$STATE_DIR/NSFileViewer" 2>/dev/null; }
handler() { cat "$STATE_DIR/folder-handler" 2>/dev/null || echo com.apple.finder; }

echo "Info.plist and entitlements"
python_command="$(command -v python3 || command -v python || true)"
if [ -z "$python_command" ]; then
    fail "python available" "python is needed to parse property lists"
else
    rendered="$root/Info.plist"
    sed -e 's|@BUNDLE_ID@|dev.folio.Folio|g' -e 's|@VERSION@|1.2.3|g' -e 's|@MIN_MACOS@|13.0|g' "$macos_directory/Info.plist.template" > "$rendered"
    result="$("$python_command" -I -c '
import plistlib, sys
info = plistlib.load(open(sys.argv[1], "rb"))
assert info["CFBundleIdentifier"] == "dev.folio.Folio"
assert info["CFBundleShortVersionString"] == info["CFBundleVersion"] == "1.2.3"
assert info["CFBundleExecutable"] == "folio" and info["CFBundlePackageType"] == "APPL"
assert info["NSHighResolutionCapable"] is True
doc = info["CFBundleDocumentTypes"][0]
assert doc["LSItemContentTypes"] == ["public.folder"], doc
assert doc["LSHandlerRank"] == "Alternate" and doc["CFBundleTypeRole"] == "Viewer"
assert info["NSAppleEventsUsageDescription"]
assert plistlib.load(open(sys.argv[2], "rb")) == {"com.apple.security.automation.apple-events": True}
print("ok")' "$rendered" "$macos_directory/entitlements.plist" 2>&1)"
    check "Info.plist renders to a valid plist with a folder document type" test "$result" = "ok"
    check "Info.plist has no unreplaced placeholders" bash -c "! grep -q '@[A-Z_]*@' '$rendered'"
fi

echo "register-folio.sh"
new_sandbox
bash "$register_script" register --app "$app" --default-folder-handler --dry-run > "$sandbox/out" 2>&1
check "dry run prints the plan and changes nothing" bash -c "grep -q 'Dry run' '$sandbox/out' && [ ! -e '$FOLIO_REGISTRATION_STATE' ] && ! grep -q '^lsregister\|^defaults write\|^duti -s' '$LOG'"

new_sandbox
bash "$register_script" register --app "$app" > "$sandbox/out" 2>&1
check "plain register only registers with Launch Services" bash -c "grep -q '^lsregister -f $app' '$LOG' && ! grep -q 'defaults write\|duti -s' '$LOG'"
check "register records state" test "$(state_value bundle_id)" = "dev.folio.Folio"
bash "$register_script" unregister > "$sandbox/out" 2>&1
check "unregister unregisters the app and removes the state" bash -c "grep -q '^lsregister -u $app' '$LOG' && [ ! -e '$FOLIO_REGISTRATION_STATE' ]"

new_sandbox
echo "com.example.OtherViewer" > "$STATE_DIR/NSFileViewer"
echo "com.example.OtherHandler" > "$STATE_DIR/folder-handler"
bash "$register_script" register --app "$app" --default-folder-handler > "$sandbox/out" 2>&1
check "default handler sets NSFileViewer and public.folder" test "$(viewer)|$(handler)" = "dev.folio.Folio|dev.folio.Folio"
check "previous handlers are recorded" test "$(state_value previous_file_viewer)|$(state_value previous_folder_handler)" = "com.example.OtherViewer|com.example.OtherHandler"
bash "$register_script" register --app "$app" --default-folder-handler > "$sandbox/out" 2>&1
check "registering twice preserves both original defaults" test "$(state_value previous_file_viewer)|$(state_value previous_folder_handler)" = "com.example.OtherViewer|com.example.OtherHandler"
bash "$register_script" status > "$sandbox/out" 2>&1
check "status reports an intact default handler" grep -q 'NSFileViewer intact' "$sandbox/out"
bash "$register_script" unregister > "$sandbox/out" 2>&1
check "unregister restores the previous handlers exactly" test "$(viewer)|$(handler)" = "com.example.OtherViewer|com.example.OtherHandler"
check "unregister removes the state" test ! -e "$FOLIO_REGISTRATION_STATE"
bash "$register_script" unregister > "$sandbox/out" 2>&1
check "a second unregister is a harmless no-op" grep -q 'Nothing to remove' "$sandbox/out"

new_sandbox
bash "$register_script" register --app "$app" --default-folder-handler > /dev/null 2>&1
bash "$register_script" unregister > /dev/null 2>&1
check "with no previous NSFileViewer the preference is deleted again" bash -c "[ ! -e '$STATE_DIR/NSFileViewer' ] && grep -q 'defaults delete -g NSFileViewer' '$LOG'"

new_sandbox
bash "$register_script" register --app "$app" --default-folder-handler > /dev/null 2>&1
echo "com.example.UserChoice" > "$STATE_DIR/NSFileViewer"
bash "$register_script" unregister > "$sandbox/out" 2>&1
check "a preference changed after registration is left alone, with a warning" bash -c "[ \"\$(cat '$STATE_DIR/NSFileViewer')\" = com.example.UserChoice ] && grep -q 'leaving it alone' '$sandbox/out'"

new_sandbox
printf 'com.example.OtherViewer' > "$STATE_DIR/NSFileViewer"
bash "$register_script" register --app "$app" --default-folder-handler > /dev/null 2>&1
bash "$register_script" register --app "$app" > /dev/null 2>&1
check "re-registering without the handler undoes the earlier handler change" test "$(viewer)|$(handler)" = "com.example.OtherViewer|com.apple.finder"
bash "$register_script" unregister > /dev/null 2>&1

new_sandbox
printf 'com.example.OtherViewer' > "$STATE_DIR/NSFileViewer"
FAKE_FAIL_ON="|duti -s|" bash "$register_script" register --app "$app" --default-folder-handler > "$sandbox/out" 2>&1
rc=$?
check "a failure part-way rolls back and leaves no state" bash -c "[ $rc -ne 0 ] && [ ! -e '$FOLIO_REGISTRATION_STATE' ] && [ \"\$(cat '$STATE_DIR/NSFileViewer')\" = com.example.OtherViewer ] && grep -q 'rolled back' '$sandbox/out'"

new_sandbox
mkdir -p "$sandbox/nostubduti"
for tool in "$STUBS"/*; do [ "$(basename "$tool")" = duti ] || cp "$tool" "$sandbox/nostubduti/"; done
PATH="$sandbox/nostubduti:/usr/bin:/bin" bash "$register_script" register --app "$app" --default-folder-handler > "$sandbox/out" 2>&1
check "without duti only NSFileViewer is set and the user is told" bash -c "grep -q 'duti not found' '$sandbox/out' && [ \"\$(cat '$STATE_DIR/NSFileViewer')\" = dev.folio.Folio ]"
PATH="$sandbox/nostubduti:/usr/bin:/bin" bash "$register_script" unregister > /dev/null 2>&1

new_sandbox
FAKE_UNAME=Linux bash "$register_script" register --app "$app" > "$sandbox/out" 2>&1
rc=$?
check "register refuses to run off macOS" bash -c "[ $rc -ne 0 ] && grep -q 'only runs on macOS' '$sandbox/out' && [ ! -s '$LOG' ]"

new_sandbox
bash "$register_script" register --app "$sandbox/missing/Folio.app" > "$sandbox/out" 2>&1
check "register refuses a missing app and writes no state" bash -c "grep -q 'not found' '$sandbox/out' && [ ! -e '$FOLIO_REGISTRATION_STATE' ]"

new_sandbox
FAKE_BUNDLE_ID='evil; rm -rf ~' bash "$register_script" register --app "$app" > "$sandbox/out" 2>&1
check "an unexpected bundle identifier is rejected" bash -c "grep -q 'unexpected bundle identifier' '$sandbox/out' && ! grep -q '^lsregister' '$LOG'"

new_sandbox
bash "$register_script" frobnicate > "$sandbox/out" 2>&1
check "unknown actions are rejected" grep -q 'unknown action' "$sandbox/out"

echo "package-macos.sh"
make_binary() { printf '#!/bin/sh\n' > "$sandbox/folio-binary"; }

new_sandbox; make_binary
out_dir="$sandbox/out-unsigned"
bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$out_dir" --unsigned > "$sandbox/out" 2>&1
rc=$?
check "an unsigned build is clearly marked and never calls signing tools" bash -c "[ $rc -eq 0 ] && [ -f '$out_dir/Folio-1.2.3-macos-universal-UNSIGNED.dmg' ] && ! grep -q '^codesign\|^xcrun' '$LOG' && grep -q UNSIGNED '$sandbox/out'"
check "the app bundle has a rendered Info.plist, binary and registration script" bash -c "
    grep -q '<string>1.2.3</string>' '$out_dir/Folio.app/Contents/Info.plist' &&
    grep -q '<string>dev.folio.Folio</string>' '$out_dir/Folio.app/Contents/Info.plist' &&
    [ -f '$out_dir/Folio.app/Contents/MacOS/folio' ] &&
    [ -f '$out_dir/Folio.app/Contents/Resources/register-folio.sh' ]"
check "the checksum file holds the checksum line and nothing else" test \
    "$(cat "$out_dir/SHA256SUMS-UNSIGNED.txt")" = "$(printf '0%.0s' {1..64})  Folio-1.2.3-macos-universal-UNSIGNED.dmg"

new_sandbox; make_binary
out_dir="$sandbox/out-signed"
FOLIO_CODESIGN_IDENTITY="Developer ID Application: Example (TEAM123456)" FOLIO_NOTARY_PROFILE="folio-notary" \
    bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$out_dir" > "$sandbox/out" 2>&1
rc=$?
check "a signed build succeeds" test $rc -eq 0
check "the app is signed with the hardened runtime, timestamp and entitlements" log_has "codesign --force --timestamp --options runtime --sign Developer ID Application: Example (TEAM123456) --entitlements"
check "the app is notarized and stapled before it goes into the disk image" bash -c "$(declare -f log_line_of before); LOG='$LOG'; before 'ditto -c -k' 'notarytool submit' && before 'notarytool submit' 'stapler staple $out_dir/Folio.app' && before 'stapler staple $out_dir/Folio.app' 'hdiutil create'"
check "the disk image is signed, notarized, stapled and assessed after creation" bash -c "$(declare -f log_line_of before); LOG='$LOG'; before 'hdiutil create' 'codesign --force --timestamp --options runtime --sign Developer ID Application: Example (TEAM123456) $out_dir/Folio-1.2.3-macos-universal.dmg' && before 'stapler staple $out_dir/Folio-1.2.3-macos-universal.dmg' 'spctl --assess --type open'"
check "notarization uses the keychain profile, not credentials" bash -c "grep -q 'notarytool submit .* --keychain-profile folio-notary --wait' '$LOG' && ! grep -Eqi 'password|apple-id|--team-id|--key ' '$LOG'"
check "the signed disk image has no UNSIGNED mark" test -f "$out_dir/Folio-1.2.3-macos-universal.dmg"

new_sandbox; make_binary
bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" > "$sandbox/out" 2>&1
check "a release build without an identity stops before doing anything" bash -c "grep -q FOLIO_CODESIGN_IDENTITY '$sandbox/out' && [ ! -s '$LOG' ] && [ ! -e '$sandbox/o/Folio.app' ]"
FOLIO_CODESIGN_IDENTITY=x bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" > "$sandbox/out" 2>&1
check "a release build without a notary profile stops before doing anything" bash -c "grep -q FOLIO_NOTARY_PROFILE '$sandbox/out' && [ ! -s '$LOG' ]"

new_sandbox; make_binary
FOLIO_CODESIGN_IDENTITY=x FOLIO_NOTARY_PROFILE=p FAKE_NOTARY_STATUS=Invalid \
    bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" > "$sandbox/out" 2>&1
rc=$?
check "a rejected notarization fails the build and publishes nothing" bash -c "[ $rc -ne 0 ] && grep -q 'not accepted' '$sandbox/out' && [ ! -e '$sandbox/o/SHA256SUMS.txt' ] && ! grep -q hdiutil '$LOG'"

new_sandbox; make_binary
FOLIO_CODESIGN_IDENTITY=x FOLIO_NOTARY_PROFILE=p FAKE_FAIL_ON="|codesign --force|" \
    bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" > "$sandbox/out" 2>&1
rc=$?
check "a signing failure aborts the build" bash -c "[ $rc -ne 0 ] && ! grep -q 'notarytool\|hdiutil' '$LOG'"

new_sandbox; make_binary
bash "$package_script" --version "1.2" --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" --unsigned > "$sandbox/out" 2>&1
check "an invalid version is rejected" grep -q 'version must look like' "$sandbox/out"
FOLIO_BUNDLE_ID='bad id;' bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" --unsigned > "$sandbox/out" 2>&1
check "an invalid bundle identifier is rejected" grep -q 'invalid bundle identifier' "$sandbox/out"
FAKE_UNAME=Linux bash "$package_script" --version 1.2.3 --binary "$sandbox/folio-binary" --output-dir "$sandbox/o" --unsigned > "$sandbox/out" 2>&1
check "packaging refuses to run off macOS" grep -q 'needs macOS' "$sandbox/out"

echo "Repository hygiene"
check "no private keys or credentials are committed under packaging/" bash -c "! grep -rIlE 'BEGIN (RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY|AKIA[0-9A-Z]{16}|password[[:space:]]*=[[:space:]]*[\"'\\'']?[A-Za-z0-9]{6,}' '$tests_directory/..' --exclude-dir=tests"
check "shell scripts use LF line endings" bash -c "! grep -rIl \$'\\r' '$macos_directory' '$tests_directory'/*.sh '$tests_directory/../updates'/*.py 2>/dev/null"

echo
echo "macOS packaging tests: $passed passed, $failed failed"
if [ "$failed" -gt 0 ]; then printf '  %s\n' "${failures[@]}"; exit 1; fi
exit 0

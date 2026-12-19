#!/bin/bash
# Reversible, per-user macOS integration for Folio.
#
#   register-folio.sh register   [--app PATH] [--default-folder-handler] [--dry-run]
#   register-folio.sh unregister [--dry-run]
#   register-folio.sh status
#
# register    Registers Folio.app with Launch Services so it is offered in
#             "Open With" for folders. With --default-folder-handler it also
#             asks other apps to show folders in Folio (the NSFileViewer
#             preference) and makes Folio the handler of public.folder (needs
#             the third-party `duti` tool). Finder itself is never replaced.
# unregister  Restores exactly what register recorded and removes the
#             registration. Run it BEFORE deleting Folio.app.
#
# The previous values are saved in a small state file first, so the script can
# undo a half-finished registration. A value that someone changed afterwards is
# left alone. Nothing here needs administrator rights.
set -euo pipefail

STATE_FILE="${FOLIO_REGISTRATION_STATE:-$HOME/Library/Application Support/Folio/registration-state}"
LSREGISTER="${FOLIO_LSREGISTER:-/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister}"
PLISTBUDDY="${FOLIO_PLISTBUDDY:-/usr/libexec/PlistBuddy}"

app_path="/Applications/Folio.app"
set_default_handler=0
dry_run=0
action=""

die() { echo "register-folio: $*" >&2; exit 1; }
warn() { echo "register-folio: warning: $*" >&2; }

# Echo a command and run it unless this is a dry run.
run() {
    echo "+ $*"
    if [ "$dry_run" -eq 0 ]; then "$@"; fi
}

parse_arguments() {
    [ $# -ge 1 ] || die "usage: register-folio.sh register|unregister|status [options]"
    action="$1"; shift
    while [ $# -gt 0 ]; do
        case "$1" in
            --app) [ $# -ge 2 ] || die "--app needs a path"; app_path="$2"; shift 2 ;;
            --default-folder-handler) set_default_handler=1; shift ;;
            --dry-run) dry_run=1; shift ;;
            *) die "unknown option: $1" ;;
        esac
    done
    case "$action" in register|unregister|status) ;; *) die "unknown action: $action" ;; esac
}

require_macos() {
    [ "$(uname -s)" = "Darwin" ] || die "this script only runs on macOS"
}

# Bundle identifiers become command arguments and state values: allow only the
# characters Apple allows.
require_bundle_id() {
    case "$1" in
        ""|*[!A-Za-z0-9.-]*) die "unexpected bundle identifier: '$1'" ;;
    esac
}

# State file: one `key=value` per line, parsed (never sourced).
state_value() {
    local wanted="$1" key value
    [ -f "$STATE_FILE" ] || return 0
    while IFS='=' read -r key value; do
        if [ "$key" = "$wanted" ]; then printf '%s' "$value"; return 0; fi
    done < "$STATE_FILE"
}

write_state() {
    local temporary="$STATE_FILE.tmp.$$"
    mkdir -p "$(dirname "$STATE_FILE")"
    ( umask 077; cat > "$temporary" )
    mv -f "$temporary" "$STATE_FILE"
}

current_file_viewer() { defaults read -g NSFileViewer 2>/dev/null || true; }

current_folder_handler() {
    command -v duti >/dev/null 2>&1 || return 0
    duti -d public.folder 2>/dev/null || true
}

restore_registration() {
    local app bundle_id handler_changed
    app="$(state_value app)"
    bundle_id="$(state_value bundle_id)"
    handler_changed="$(state_value default_handler)"
    require_bundle_id "$bundle_id"

    if [ "$handler_changed" = "1" ]; then
        if [ "$(current_file_viewer)" = "$bundle_id" ]; then
            if [ "$(state_value previous_file_viewer_set)" = "1" ]; then
                run defaults write -g NSFileViewer -string "$(state_value previous_file_viewer)"
            else
                run defaults delete -g NSFileViewer
            fi
        else
            warn "NSFileViewer was changed after registration; leaving it alone"
        fi

        if [ "$(state_value folder_handler_changed)" = "1" ]; then
            local current_handler
            current_handler="$(current_folder_handler)"
            [ -n "$current_handler" ] || die "cannot read public.folder with duti; restore duti and retry unregister"
            if [ "$current_handler" = "$bundle_id" ]; then
                local previous_handler
                previous_handler="$(state_value previous_folder_handler)"
                require_bundle_id "$previous_handler"
                run duti -s "$previous_handler" public.folder all
            else
                warn "the public.folder handler was changed after registration; leaving it alone"
            fi
        fi
    fi
    # Launch Services drops the registration even if the app is already gone.
    run "$LSREGISTER" -u "$app" || warn "lsregister could not unregister $app"
}

do_register() {
    require_macos
    [ -d "$app_path" ] || die "Folio.app not found at $app_path (use --app)"
    [ -f "$app_path/Contents/Info.plist" ] || die "$app_path is not an app bundle"
    local bundle_id
    bundle_id="$("$PLISTBUDDY" -c 'Print :CFBundleIdentifier' "$app_path/Contents/Info.plist")"
    require_bundle_id "$bundle_id"
    case "$app_path" in *$'\n'*|*=*) die "unsupported characters in the app path" ;; esac

    # Read the original defaults only after undoing an earlier registration.
    if [ "$dry_run" -eq 0 ] && [ -f "$STATE_FILE" ]; then
        do_unregister
    fi
    local prior_viewer prior_viewer_set=0 prior_handler="" folder_handler_changed=0
    if [ "$set_default_handler" -eq 1 ]; then
        prior_viewer="$(current_file_viewer)"
        case "$prior_viewer" in *$'\n'*) die "NSFileViewer holds an unexpected multi-line value" ;; esac
        if [ -n "$prior_viewer" ]; then prior_viewer_set=1; fi
        if command -v duti >/dev/null 2>&1; then
            prior_handler="$(current_folder_handler)"
            if [ -n "$prior_handler" ]; then
                require_bundle_id "$prior_handler"
                folder_handler_changed=1
            else
                warn "could not read the current public.folder handler; leaving it unchanged"
            fi
        else
            warn "duti not found: only the NSFileViewer preference will be set (brew install duti)"
        fi
    fi

    if [ "$dry_run" -eq 1 ]; then
        echo "Dry run: nothing is changed. Registration would run:"
    else
        write_state <<STATE
schema=1
app=$app_path
bundle_id=$bundle_id
default_handler=$set_default_handler
previous_file_viewer_set=$prior_viewer_set
previous_file_viewer=${prior_viewer:-}
folder_handler_changed=$folder_handler_changed
previous_folder_handler=$prior_handler
STATE
    fi

    if ! { run "$LSREGISTER" -f "$app_path" \
        && { [ "$set_default_handler" -eq 0 ] || run defaults write -g NSFileViewer -string "$bundle_id"; } \
        && { [ "$folder_handler_changed" -eq 0 ] || run duti -s "$bundle_id" public.folder all; }; }; then
        warn "registration failed; rolling back"
        restore_registration || true
        rm -f "$STATE_FILE"
        die "registration was rolled back"
    fi
    [ "$dry_run" -eq 1 ] || echo "Registered. Undo with: register-folio.sh unregister"
}

do_unregister() {
    require_macos
    if [ ! -f "$STATE_FILE" ]; then
        echo "Nothing to remove: no registration state at $STATE_FILE"
        return 0
    fi
    [ "$(state_value schema)" = "1" ] || die "unsupported registration state in $STATE_FILE"
    restore_registration
    [ "$dry_run" -eq 1 ] || rm -f "$STATE_FILE"
    echo "Folio registration removed."
}

do_status() {
    if [ ! -f "$STATE_FILE" ]; then echo "Folio is not registered."; return 0; fi
    echo "Registered: $(state_value app) ($(state_value bundle_id))"
    if [ "$(state_value default_handler)" = "1" ]; then
        local intact="intact"
        [ "$(current_file_viewer)" = "$(state_value bundle_id)" ] || intact="changed since registration"
        echo "Default folder handler: NSFileViewer $intact"
    else
        echo "Default folder handler: not enabled"
    fi
}

parse_arguments "$@"
case "$action" in
    register) do_register ;;
    unregister) do_unregister ;;
    status) do_status ;;
esac

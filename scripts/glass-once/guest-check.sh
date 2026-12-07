#!/bin/bash
set -euo pipefail
umask 077

work="$RUNNER_TEMP/voiceport-pr150-transparency"
domain=com.apple.universalaccess
key=reduceTransparency

require_guest() {
    test "${GITHUB_ACTIONS:-}" = true
    test "${RUNNER_ENVIRONMENT:-}" = github-hosted
    test "$(sysctl -n kern.hv_vmm_present)" = 1
    test "$(sw_vers -productVersion | cut -d. -f1)" = 26
}

observe_enabled() {
    "$work/guest-state" | tee "$work/last-observation.txt" | grep -q 'reduce_transparency=true$'
}

case "$1" in
preflight)
    require_guest
    mkdir "$work"
    xcrun swiftc "$PROBE/guest-state.swift" -o "$work/guest-state"
    "$work/guest-state" | tee "$work/initial-observation.txt"
    if ! grep -q 'reduce_transparency=true$' "$work/initial-observation.txt"; then
        if value=$(defaults read "$domain" "$key" 2>"$work/defaults.read.stderr"); then
            case "$value" in 0|1) printf '%s\n' "$value" > "$work/original-key" ;; *) exit 78 ;; esac
        else
            grep -qi 'does not exist' "$work/defaults.read.stderr" || exit 78
            printf '%s\n' absent > "$work/original-key"
        fi
        if ! defaults write "$domain" "$key" -bool true >"$work/defaults.write.log" 2>&1; then
            printf '%s\n' 'The disposable guest rejected the accessibility preference write.'
            exit 78
        fi
        printf '%s\n' 'Disposable guest accessibility preference write exited 0.'
        for attempt in 1 2 3 4 5; do
            if observe_enabled; then break; fi
            sleep 1
        done
    fi
    if ! observe_enabled; then
        cat "$work/last-observation.txt"
        printf '%s\n' 'NSWorkspace did not observe the enabled state. No enabled-state capture was run.'
        exit 78
    fi
    cat "$work/last-observation.txt"
    printf 'enabled=true\n' >> "$GITHUB_OUTPUT"
    ;;
capture)
    require_guest
    observe_enabled
    run=$(python3 -I "$PROBE/run-probe.py" candidate)
    jq -e '.passed and (.results | length == 1) and (.results[0] | .reduce_transparency_observed and .cleanup_confirmed and (.left_descendants | not) and (.images | length == 16))' "$run/report.json" > /dev/null
    jq '{passed,macos,source_revision:.results[0].manifest.source_revision,exit:.results[0].exit_code,cleanup:.results[0].cleanup_confirmed,reduce_transparency:.results[0].reduce_transparency_observed,scenes:(.results[0].images|length)}' "$run/report.json"
    ;;
restore)
    require_guest
    if test -f "$work/original-key"; then
        value=$(<"$work/original-key")
        case "$value" in
            absent)
                if defaults read "$domain" "$key" >/dev/null 2>&1; then
                    defaults delete "$domain" "$key"
                fi
                ! defaults read "$domain" "$key" >/dev/null 2>&1
                ;;
            0|1)
                defaults write "$domain" "$key" -bool "$value"
                test "$(defaults read "$domain" "$key")" = "$value"
                ;;
        esac
        "$work/guest-state"
        printf '%s\n' 'Disposable guest preference key restored and read back.'
    fi
    ;;
*) exit 2 ;;
esac

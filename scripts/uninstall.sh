#!/usr/bin/env bash
# uninstall.sh: clean Tier-1 and Tier-2 (--purge-data) removal for OwO Mux.
# Implements policies/release-and-versioning.md §6 and policies/security.md §2/§4/§5.
set -euo pipefail

BUNDLE_ID="dev.constdecimalserrno.owo-mux"
APP_NAME="OwO Mux"
EXECUTABLE_NAME="owo-mux"
LAUNCH_AGENT_LABEL="dev.constdecimalserrno.owo-mux.tmux-aqua"
KEYCHAIN_SERVICE="${BUNDLE_ID}"
KEYCHAIN_MAX_ITEMS=64

PURGE_DATA=0
DRY_RUN=0
ASSUME_YES=0
SAFETY_ERRORS=0

usage() {
    cat >&2 <<USAGE
Usage:
  $0 [--purge-data] [--dry-run] [--yes]

Options:
  --purge-data   Tier-2 Crypto-Shred: delete macOS Keychain keys first, remove user
                 data/config (~/Library/Application Support/owo/mux, ~/.config/owo/mux.toml),
                 and reset TCC permissions for ${BUNDLE_ID}.
  --dry-run      Print every action and path that would be touched without modifying the system.
  --yes, -y      Skip interactive confirmation (for non-interactive or 'owo uninstall' delegation).
  -h, --help     Print this help message.
USAGE
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --purge-data)
            PURGE_DATA=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        --yes|-y)
            ASSUME_YES=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            printf 'error: unknown argument: %s\n' "$1" >&2
            usage
            exit 2
            ;;
    esac
done

strip_trailing_slashes() {
    local p="$1"
    while [[ "${#p}" -gt 1 && "${p}" == */ ]]; do
        p="${p%/}"
    done
    printf '%s' "${p}"
}

validate_base_dir() {
    local label="$1"
    local p="$2"
    if [[ -z "${p}" ]]; then
        printf 'error: %s is empty\n' "${label}" >&2
        exit 1
    fi
    if [[ "${p}" != /* ]]; then
        printf 'error: %s must be an absolute path: %s\n' "${label}" "${p}" >&2
        exit 1
    fi
    if [[ "${p}" == "/" ]]; then
        printf 'error: refusing root directory for %s\n' "${label}" >&2
        exit 1
    fi
    case "${p}" in
        *[[:cntrl:]]*)
            printf 'error: %s contains control characters\n' "${label}" >&2
            exit 1
            ;;
        */..|*/../*|../*|..)
            printf 'error: %s contains path traversal component: %s\n' "${label}" "${p}" >&2
            exit 1
            ;;
    esac
}

HOME_DIR="$(strip_trailing_slashes "${HOME:-}")"
validate_base_dir "HOME" "${HOME_DIR}"

APPS_DIR="$(strip_trailing_slashes "${OWO_MUX_APPLICATIONS_DIR:-/Applications}")"
validate_base_dir "OWO_MUX_APPLICATIONS_DIR" "${APPS_DIR}"

BREW_BIN_DIR="$(strip_trailing_slashes "${OWO_MUX_BREW_BIN_DIR:-/opt/homebrew/bin}")"
validate_base_dir "OWO_MUX_BREW_BIN_DIR" "${BREW_BIN_DIR}"

USR_LOCAL_BIN_DIR="$(strip_trailing_slashes "${OWO_MUX_USR_LOCAL_BIN_DIR:-/usr/local/bin}")"
validate_base_dir "OWO_MUX_USR_LOCAL_BIN_DIR" "${USR_LOCAL_BIN_DIR}"

DARWIN_TEMP_RAW="${DARWIN_USER_TEMP_DIR:-}"
if [[ -z "${DARWIN_TEMP_RAW}" ]] && command -v getconf >/dev/null 2>&1; then
    DARWIN_TEMP_RAW="$(getconf DARWIN_USER_TEMP_DIR 2>/dev/null || true)"
fi
DARWIN_TEMP_DIR=""
if [[ -n "${DARWIN_TEMP_RAW}" ]]; then
    DARWIN_TEMP_DIR="$(strip_trailing_slashes "${DARWIN_TEMP_RAW}")"
    validate_base_dir "DARWIN_USER_TEMP_DIR" "${DARWIN_TEMP_DIR}"
    if [[ "${DARWIN_TEMP_DIR}" == "/tmp" || "${DARWIN_TEMP_DIR}" == "/private/tmp" ]]; then
        printf 'error: refusing shared /tmp path for DARWIN_USER_TEMP_DIR: %s\n' "${DARWIN_TEMP_DIR}" >&2
        exit 1
    fi
fi

log_action() {
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        printf '[dry-run] %s\n' "$1"
    else
        printf '%s\n' "$1"
    fi
}

check_sensitive_path_safe() {
    local target="$1"
    shift

    local parent
    for parent in "$@"; do
        if [[ -n "${parent}" && -L "${parent}" ]]; then
            printf 'error: refusing to traverse symlink parent: %s\n' "${parent}" >&2
            SAFETY_ERRORS=$((SAFETY_ERRORS + 1))
            return 1
        fi
    done
    if [[ -L "${target}" ]]; then
        printf 'error: refusing to remove symlink at sensitive path: %s\n' "${target}" >&2
        SAFETY_ERRORS=$((SAFETY_ERRORS + 1))
        return 1
    fi
    return 0
}

remove_dir_safe() {
    local target="$1"
    local always_report_dry_run="$2"
    shift 2

    if ! check_sensitive_path_safe "${target}" "$@"; then
        return 0
    fi
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        if [[ "${always_report_dry_run}" -eq 1 || -d "${target}" ]]; then
            log_action "remove directory: ${target}"
        fi
        return 0
    fi
    if [[ -d "${target}" ]]; then
        log_action "remove directory: ${target}"
        rm -rf -- "${target}"
    elif [[ -e "${target}" ]]; then
        printf 'error: refusing to remove non-directory at expected directory path: %s\n' "${target}" >&2
        SAFETY_ERRORS=$((SAFETY_ERRORS + 1))
    fi
}

remove_file_safe() {
    local target="$1"
    local always_report_dry_run="$2"
    shift 2

    if ! check_sensitive_path_safe "${target}" "$@"; then
        return 0
    fi
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        if [[ "${always_report_dry_run}" -eq 1 || -e "${target}" ]]; then
            log_action "remove file: ${target}"
        fi
        return 0
    fi
    if [[ -d "${target}" ]]; then
        printf 'error: refusing to remove directory at expected file path: %s\n' "${target}" >&2
        SAFETY_ERRORS=$((SAFETY_ERRORS + 1))
    elif [[ -e "${target}" ]]; then
        log_action "remove file: ${target}"
        rm -f -- "${target}"
    fi
}

remove_cli_entry() {
    local target="$1"
    local require_owo_target="$2"

    if [[ -L "${target}" ]]; then
        local link_dest
        link_dest="$(readlink -- "${target}" 2>/dev/null || true)"
        if [[ "${require_owo_target}" -eq 1 ]]; then
            case "${link_dest}" in
                *"${APP_NAME}.app"*|*"${EXECUTABLE_NAME}"*) ;;
                *)
                    printf 'warning: skipping unrelated symlink: %s -> %s\n' "${target}" "${link_dest}" >&2
                    return 0
                    ;;
            esac
        fi
        log_action "remove CLI symlink: ${target}"
        if [[ "${DRY_RUN}" -eq 0 ]]; then
            rm -f -- "${target}"
        fi
        return 0
    fi

    if [[ -f "${target}" && "${require_owo_target}" -eq 0 ]]; then
        log_action "remove CLI binary: ${target}"
        if [[ "${DRY_RUN}" -eq 0 ]]; then
            rm -f -- "${target}"
        fi
        return 0
    fi

    if [[ "${DRY_RUN}" -eq 1 && ! -e "${target}" && "${require_owo_target}" -eq 0 ]]; then
        log_action "remove CLI symlink/binary if present: ${target}"
    fi
}

stop_app_and_daemon() {
    log_action "stop application: ${APP_NAME} (${BUNDLE_ID})"
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        return 0
    fi

    local uid_val
    uid_val="$(id -u)"
    if command -v pgrep >/dev/null 2>&1 && pgrep -u "${uid_val}" -x "${EXECUTABLE_NAME}" >/dev/null 2>&1; then
        if command -v osascript >/dev/null 2>&1; then
            osascript -e "tell application id \"${BUNDLE_ID}\" to quit" >/dev/null 2>&1 || true
        fi
        local i=0
        while [[ "${i}" -lt 5 ]]; do
            if ! pgrep -u "${uid_val}" -x "${EXECUTABLE_NAME}" >/dev/null 2>&1; then
                break
            fi
            sleep 1
            i=$((i + 1))
        done
        if pgrep -u "${uid_val}" -x "${EXECUTABLE_NAME}" >/dev/null 2>&1 && command -v pkill >/dev/null 2>&1; then
            pkill -TERM -u "${uid_val}" -x "${EXECUTABLE_NAME}" >/dev/null 2>&1 || true
            sleep 1
            if pgrep -u "${uid_val}" -x "${EXECUTABLE_NAME}" >/dev/null 2>&1; then
                pkill -KILL -u "${uid_val}" -x "${EXECUTABLE_NAME}" >/dev/null 2>&1 || true
            fi
        fi
    fi
}

unload_launch_agent() {
    local uid_val plist_path
    uid_val="$(id -u)"
    plist_path="${HOME_DIR}/Library/LaunchAgents/${LAUNCH_AGENT_LABEL}.plist"

    log_action "launchctl bootout gui/${uid_val}/${LAUNCH_AGENT_LABEL}"
    if [[ "${DRY_RUN}" -eq 0 ]] && command -v launchctl >/dev/null 2>&1; then
        launchctl bootout "gui/${uid_val}/${LAUNCH_AGENT_LABEL}" >/dev/null 2>&1 || true
    fi
    remove_file_safe "${plist_path}" 1 "${HOME_DIR}/Library/LaunchAgents"
}

shred_keychain_keys() {
    log_action "security delete-generic-password -s ${KEYCHAIN_SERVICE}"
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        return 0
    fi
    if ! command -v security >/dev/null 2>&1; then
        return 0
    fi

    local deleted=0
    local rc=0
    while [[ "${deleted}" -lt "${KEYCHAIN_MAX_ITEMS}" ]]; do
        rc=0
        security delete-generic-password -s "${KEYCHAIN_SERVICE}" >/dev/null 2>&1 || rc=$?
        if [[ "${rc}" -eq 0 ]]; then
            deleted=$((deleted + 1))
            continue
        fi
        # Exit 44 is errSecItemNotFound; stop once all matching items are shredded.
        if [[ "${rc}" -eq 44 ]]; then
            break
        fi
        printf 'error: security delete-generic-password failed with status %d\n' "${rc}" >&2
        SAFETY_ERRORS=$((SAFETY_ERRORS + 1))
        break
    done
    if [[ "${deleted}" -ge "${KEYCHAIN_MAX_ITEMS}" ]]; then
        printf 'error: reached Keychain deletion cap (%d items); re-run to finish crypto-shred\n' "${KEYCHAIN_MAX_ITEMS}" >&2
        SAFETY_ERRORS=$((SAFETY_ERRORS + 1))
    fi
}

reset_tcc_permissions() {
    log_action "tccutil reset All ${BUNDLE_ID}"
    if [[ "${DRY_RUN}" -eq 0 ]] && command -v tccutil >/dev/null 2>&1; then
        tccutil reset All "${BUNDLE_ID}" >/dev/null 2>&1 || true
    fi
}

confirm_uninstall() {
    if [[ "${DRY_RUN}" -eq 1 || "${ASSUME_YES}" -eq 1 ]]; then
        return 0
    fi
    if [[ ! -t 0 ]]; then
        printf 'error: non-interactive shell; re-run with --yes (or --dry-run to preview)\n' >&2
        exit 1
    fi

    if [[ "${PURGE_DATA}" -eq 1 ]]; then
        printf 'This will uninstall %s and PERMANENTLY PURGE Keychain keys, user data, config, and TCC grants.\n' "${APP_NAME}" >&2
    else
        printf 'This will uninstall %s binaries and runtime sockets while keeping user data and config intact.\n' "${APP_NAME}" >&2
    fi
    printf 'Continue? [y/N] ' >&2
    local reply=""
    read -r reply || true
    case "${reply}" in
        y|Y|yes|YES) return 0 ;;
        *)
            printf 'Aborted.\n' >&2
            exit 1
            ;;
    esac
}

confirm_uninstall

# Step 1: Stop running processes and unload LaunchAgents.
stop_app_and_daemon
unload_launch_agent

# Step 2 (Tier-2 Crypto-Shred): Delete macOS Keychain keys FIRST before touching disk vaults/data.
if [[ "${PURGE_DATA}" -eq 1 ]]; then
    shred_keychain_keys
fi

# Step 3 (Tier-1): Remove installed .app bundles, CLI symlinks, runtime sockets, and caches.
remove_dir_safe "${APPS_DIR}/${APP_NAME}.app" 1 "${APPS_DIR}"
remove_dir_safe "${HOME_DIR}/Applications/${APP_NAME}.app" 0 "${HOME_DIR}/Applications"

remove_cli_entry "${BREW_BIN_DIR}/${EXECUTABLE_NAME}" 1
remove_cli_entry "${USR_LOCAL_BIN_DIR}/${EXECUTABLE_NAME}" 1
remove_cli_entry "${HOME_DIR}/.local/bin/${EXECUTABLE_NAME}" 0
remove_cli_entry "${HOME_DIR}/.cargo/bin/${EXECUTABLE_NAME}" 1

OWO_SUPPORT_DIR="${HOME_DIR}/Library/Application Support/owo"
MUX_SUPPORT_DIR="${OWO_SUPPORT_DIR}/mux"
LEGACY_SUPPORT_DIR="${HOME_DIR}/Library/Application Support/owo-mux"

remove_file_safe "${MUX_SUPPORT_DIR}/control.sock" 1 "${HOME_DIR}/Library/Application Support" "${OWO_SUPPORT_DIR}" "${MUX_SUPPORT_DIR}"
remove_file_safe "${LEGACY_SUPPORT_DIR}/control.sock" 0 "${HOME_DIR}/Library/Application Support" "${LEGACY_SUPPORT_DIR}"
remove_file_safe "${MUX_SUPPORT_DIR}/lid-sleep-disabled.marker" 0 "${HOME_DIR}/Library/Application Support" "${OWO_SUPPORT_DIR}" "${MUX_SUPPORT_DIR}"

if [[ -n "${DARWIN_TEMP_DIR}" ]]; then
    remove_dir_safe "${DARWIN_TEMP_DIR}/owo-ssh" 1 "${DARWIN_TEMP_DIR}"
fi

remove_dir_safe "${HOME_DIR}/Library/Caches/owo-mux" 1 "${HOME_DIR}/Library/Caches"
remove_dir_safe "${HOME_DIR}/Library/Caches/${BUNDLE_ID}" 1 "${HOME_DIR}/Library/Caches"

# Step 4 (Tier-2): Remove user data, config overlays, preferences, saved state, and reset TCC.
if [[ "${PURGE_DATA}" -eq 1 ]]; then
    remove_dir_safe "${MUX_SUPPORT_DIR}" 1 "${HOME_DIR}/Library/Application Support" "${OWO_SUPPORT_DIR}"
    remove_dir_safe "${LEGACY_SUPPORT_DIR}" 1 "${HOME_DIR}/Library/Application Support"
    remove_file_safe "${HOME_DIR}/.config/owo/mux.toml" 1 "${HOME_DIR}/.config" "${HOME_DIR}/.config/owo"
    remove_file_safe "${HOME_DIR}/Library/Preferences/${BUNDLE_ID}.plist" 1 "${HOME_DIR}/Library/Preferences"
    remove_dir_safe "${HOME_DIR}/Library/Saved Application State/${BUNDLE_ID}.savedState" 1 "${HOME_DIR}/Library/Saved Application State"
    reset_tcc_permissions
fi

if [[ "${SAFETY_ERRORS}" -gt 0 ]]; then
    printf 'error: completed with %d path/symlink safety refusal(s)\n' "${SAFETY_ERRORS}" >&2
    exit 1
fi

#!/usr/bin/env bash
set -euo pipefail

LABEL="dev.constdecimalserrno.code-buddy.tmux-aqua"
PLIST_PATH="${HOME}/Library/LaunchAgents/${LABEL}.plist"
LOG_DIR="${HOME}/Library/Logs"
TMUX_SESSION="${CODE_BUDDY_TMUX_SESSION:-code-buddy}"
TMUX_SOCKET="${CODE_BUDDY_TMUX_SOCKET:-}"
TMUX_BIN="${CODE_BUDDY_TMUX_BIN:-$(command -v tmux || echo /opt/homebrew/bin/tmux)}"

usage() {
    cat >&2 <<USAGE
Usage:
  $0 install                   Install and load the Aqua LaunchAgent on this macOS host
  $0 uninstall                 Unload and remove the Aqua LaunchAgent on this macOS host
  $0 doctor <ssh-alias> [dir]  Verify tmux version, TCC path access (default: remote \$HOME), and Keychain lock state
USAGE
    exit 2
}

xml_escape() {
    local raw="$1"
    raw="${raw//&/&amp;}"
    raw="${raw//</&lt;}"
    raw="${raw//>/&gt;}"
    raw="${raw//\"/&quot;}"
    raw="${raw//\'/&apos;}"
    printf '%s' "${raw}"
}

install_agent() {
    if [[ ! -x "${TMUX_BIN}" ]]; then
        echo "tmux binary not found or not executable at: ${TMUX_BIN}" >&2
        exit 1
    fi

    mkdir -p "${HOME}/Library/LaunchAgents" "${LOG_DIR}"

    local escaped_bin escaped_session escaped_log_dir socket_xml=""
    escaped_bin="$(xml_escape "${TMUX_BIN}")"
    escaped_session="$(xml_escape "${TMUX_SESSION}")"
    escaped_log_dir="$(xml_escape "${LOG_DIR}")"
    if [[ -n "${TMUX_SOCKET}" ]]; then
        local escaped_socket
        escaped_socket="$(xml_escape "${TMUX_SOCKET}")"
        socket_xml="        <string>-L</string>
        <string>${escaped_socket}</string>
"
    fi

    cat > "${PLIST_PATH}" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${LABEL}</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>AbandonProcessGroup</key>
    <true/>
    <key>ProgramArguments</key>
    <array>
        <string>${escaped_bin}</string>
${socket_xml}        <string>new-session</string>
        <string>-d</string>
        <string>-A</string>
        <string>-s</string>
        <string>${escaped_session}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>StandardOutPath</key>
    <string>${escaped_log_dir}/code-buddy-tmux-aqua.out.log</string>
    <key>StandardErrorPath</key>
    <string>${escaped_log_dir}/code-buddy-tmux-aqua.err.log</string>
</dict>
</plist>
PLIST

    local uid
    uid="$(id -u)"
    launchctl bootout "gui/${uid}/${LABEL}" 2>/dev/null || true
    launchctl bootstrap "gui/${uid}" "${PLIST_PATH}"
    echo "Installed and loaded ${LABEL} in gui/${uid} (Aqua session)."
    echo "Verify with: tmux ls && security show-keychain-info ~/Library/Keychains/login.keychain-db"
}

uninstall_agent() {
    local uid
    uid="$(id -u)"
    launchctl bootout "gui/${uid}/${LABEL}" 2>/dev/null || true
    rm -f "${PLIST_PATH}"
    echo "Uninstalled ${LABEL}."
}

run_doctor() {
    local ssh_alias="${1:-}"
    local check_dir="${2:-}"
    local ssh_bin="${CODE_BUDDY_SSH_BIN:-ssh}"
    if [[ -z "${ssh_alias}" ]]; then
        echo "error: doctor requires an explicit <ssh-alias>" >&2
        usage
    fi
    if [[ "${ssh_alias}" == -* ]]; then
        echo "invalid ssh alias: ${ssh_alias}" >&2
        exit 2
    fi
    # OpenSSH joins command args for the remote shell, so single-quote check_dir explicitly before passing it to `sh -s --`.
    local remote_cmd="sh -s --"
    if [[ -n "${check_dir}" ]]; then
        local sq="'\\''"
        remote_cmd="sh -s -- '${check_dir//\'/${sq}}'"
    fi
    "${ssh_bin}" -T -- "${ssh_alias}" "${remote_cmd}" <<'REMOTE'
set -eu
export PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"
target_dir="${1:-$HOME}"
printf 'tmux: '
tmux -V
printf 'tcc: '
ls -d -- "${target_dir}" >/dev/null && printf 'ok (%s)\n' "${target_dir}"
printf 'keychain: '
security show-keychain-info "$HOME/Library/Keychains/login.keychain-db" 2>&1
REMOTE
}

case "${1:-}" in
    install) install_agent ;;
    uninstall) uninstall_agent ;;
    doctor) shift; run_doctor "$@" ;;
    *) usage ;;
esac

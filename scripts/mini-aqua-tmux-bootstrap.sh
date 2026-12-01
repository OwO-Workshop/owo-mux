#!/usr/bin/env bash
set -euo pipefail

LABEL="dev.constdecimalserrno.code-buddy.tmux-aqua"
PLIST_PATH="${HOME}/Library/LaunchAgents/${LABEL}.plist"
TMUX_SESSION="${CODE_BUDDY_TMUX_SESSION:-code-buddy}"
TMUX_BIN="${CODE_BUDDY_TMUX_BIN:-$(command -v tmux || echo /opt/homebrew/bin/tmux)}"

usage() {
    cat >&2 <<USAGE
Usage:
  $0 install                   Install and load the Aqua LaunchAgent on mini
  $0 uninstall                 Unload and remove the Aqua LaunchAgent on mini
  $0 doctor [ssh-alias] [dir]  Verify tmux version, TCC path access, and Keychain lock state
USAGE
    exit 2
}

install_agent() {
    if [[ ! -x "${TMUX_BIN}" ]]; then
        echo "tmux binary not found or not executable at: ${TMUX_BIN}" >&2
        exit 1
    fi

    mkdir -p "${HOME}/Library/LaunchAgents"
    cat > "${PLIST_PATH}" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${LABEL}</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>ProgramArguments</key>
    <array>
        <string>${TMUX_BIN}</string>
        <string>new-session</string>
        <string>-d</string>
        <string>-A</string>
        <string>-s</string>
        <string>${TMUX_SESSION}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>StandardOutPath</key>
    <string>/tmp/code-buddy-tmux-aqua.out.log</string>
    <key>StandardErrorPath</key>
    <string>/tmp/code-buddy-tmux-aqua.err.log</string>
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
    local ssh_alias="${1:-mini}"
    local check_dir="${2:-/Volumes/Tabletop}"
    ssh -T -- "${ssh_alias}" "export PATH=\"/opt/homebrew/bin:/usr/local/bin:\$PATH\"; \
        echo -n 'tmux: '; tmux -V; \
        echo -n 'tcc: '; ls -d '${check_dir}' >/dev/null && echo 'ok (${check_dir})'; \
        echo -n 'keychain: '; security show-keychain-info ~/Library/Keychains/login.keychain-db 2>&1"
}

case "${1:-}" in
    install) install_agent ;;
    uninstall) uninstall_agent ;;
    doctor) run_doctor "${2:-mini}" "${3:-/Volumes/Tabletop}" ;;
    *) usage ;;
esac

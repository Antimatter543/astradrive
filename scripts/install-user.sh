#!/bin/sh
# Installs AstraDrive for the current user only (no root): the programs in
# ~/.local/bin, the launcher and icon in ~/.local/share and, where KDE's
# development files are found, the additions to Dolphin.
# Uninstall with: scripts/install-user.sh --uninstall
# DOLPHIN_ARGS is passed to `make` (see integrations/dolphin/Makefile).
set -eu
cd "$(dirname "$0")/.."

APP_ID=io.github.antimatter543.AstraDrive
BIN="${HOME}/.local/bin"
DATA="${HOME}/.local/share"
ICON="${DATA}/icons/hicolor/scalable/apps/${APP_ID}.svg"
BUILT="${CARGO_TARGET_DIR:-target}/release"

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "${BIN}/astradrive" "${BIN}/astradrive-gui" "${ICON}" \
        "${DATA}/applications/${APP_ID}.desktop" "${HOME}/.config/autostart/${APP_ID}.desktop"
    if command -v make >/dev/null; then
        make -s -C integrations/dolphin uninstall
    fi
    echo "Removed. Settings and downloaded files are still in ~/.config, ~/.local/share and ~/.cache/astradrive."
else
    cargo build --release --locked
    install -Dm755 "${BUILT}/astradrive" "${BIN}/astradrive"
    install -Dm755 "${BUILT}/astradrive-gui" "${BIN}/astradrive-gui"
    install -Dm644 data/icons/app.svg "${ICON}"
    # The full path: menus may not have ~/.local/bin in their PATH.
    install -d "${DATA}/applications"
    sed "s|^Exec=.*|Exec=\"${BIN}/astradrive-gui\"|" "data/${APP_ID}.desktop" > "${DATA}/applications/${APP_ID}.desktop"
    if [ -n "${DOLPHIN_ARGS:-}" ] || [ -d /usr/include/KF5/KIOWidgets ]; then
        # shellcheck disable=SC2086
        make -s -C integrations/dolphin ${DOLPHIN_ARGS:-} install
        echo "Dolphin's menu and icons appear after you log out and in again."
    else
        echo "Skipped the additions to Dolphin (libkf5kio-dev is not installed)."
    fi
fi
update-desktop-database "${DATA}/applications" 2>/dev/null || true

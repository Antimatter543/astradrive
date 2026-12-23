#!/bin/sh
# Builds the package for Ubuntu 24.04 and Debian 13: dist/astradrive_VERSION_ARCH.deb
# VERSION_SUFFIX: added to the version, for builds between releases.
# DOLPHIN_ARGS is passed to `make` (see integrations/dolphin/Makefile).
set -eu
cd "$(dirname "$0")/.."

APP_ID=io.github.antimatter543.AstraDrive
BUILT="${CARGO_TARGET_DIR:-target}/release"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)${VERSION_SUFFIX:-}"
ARCH="$(dpkg --print-architecture)"
LIBDIR="usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)"
WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT
ROOT="${WORK}/root"

cargo build --release --locked
# shellcheck disable=SC2086
make -s -C integrations/dolphin BUILD="${WORK}/dolphin" ${DOLPHIN_ARGS:-} all

install -Dm755 -t "${ROOT}/usr/bin" "${BUILT}/astradrive" "${BUILT}/astradrive-gui"
install -Dm644 -t "${ROOT}/usr/share/applications" "data/${APP_ID}.desktop"
install -Dm644 data/icons/app.svg "${ROOT}/usr/share/icons/hicolor/scalable/apps/${APP_ID}.svg"
install -Dm644 -t "${ROOT}/usr/share/icons/hicolor/scalable/emblems" integrations/dolphin/icons/*.svg
install -Dm644 -t "${ROOT}/${LIBDIR}/qt5/plugins/kf5/overlayicon" "${WORK}/dolphin/astradrive_overlays.so"
install -Dm644 -t "${ROOT}/${LIBDIR}/qt5/plugins/kf5/kfileitemaction" "${WORK}/dolphin/astradrive_actions.so"
install -d "${ROOT}/usr/share/doc/astradrive"
cat > "${ROOT}/usr/share/doc/astradrive/copyright" <<EOF
AstraDrive: https://github.com/Antimatter543/astradrive
License: GPL-3.0-or-later, in full at /usr/share/common-licenses/GPL-3
EOF

# The libraries the programs need, and what they draw their icons with, which
# GTK only recommends. Not those of the Dolphin plugins: only
# Dolphin loads them, and it brings its own.
mkdir -p "${WORK}/debian" "${ROOT}/DEBIAN"
echo "Source: astradrive" > "${WORK}/debian/control"
LIBS="$(cd "${WORK}" && dpkg-shlibdeps -O root/usr/bin/astradrive root/usr/bin/astradrive-gui | sed 's/^shlibs:Depends=//')"
cat > "${ROOT}/DEBIAN/control" <<EOF
Package: astradrive
Version: ${VERSION}
Architecture: ${ARCH}
Maintainer: Antimatter543 <antimatter543@users.noreply.github.com>
Installed-Size: $(du -sk "${ROOT}/usr" | cut -f1)
Depends: adwaita-icon-theme, fuse3, librsvg2-common, ${LIBS}
Recommends: gnome-keyring | kwalletmanager
Section: net
Priority: optional
Homepage: https://github.com/Antimatter543/astradrive
Description: Google Drive as a folder, with offline files
 Shows Google Drive as a folder on this computer: files are downloaded when
 opened, and the files and folders you choose stay available offline.
EOF
mkdir -p dist
dpkg-deb --root-owner-group --build "${ROOT}" "dist/astradrive_${VERSION}_${ARCH}.deb"

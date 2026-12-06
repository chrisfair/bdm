#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')"
ARCH="amd64"
STAGE="$ROOT_DIR/dist/deb-stage"
OUT="$ROOT_DIR/dist/bdm_${VERSION}_${ARCH}.deb"

rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN"

make -C "$ROOT_DIR" install PREFIX=/usr DESTDIR="$STAGE"
gzip -9n "$STAGE"/usr/share/man/man*/*
install -Dm644 "$ROOT_DIR/LICENSE" "$STAGE/usr/share/doc/bdm/copyright"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: bdm
Version: ${VERSION}
Section: x11
Priority: optional
Architecture: ${ARCH}
Maintainer: Christopher Fair <christopherpatrickfair@gmail.com>
Depends: libgtk-4-1, libgtk4-layer-shell0, libpam0g, systemd
Recommends: hyprland | cage
Description: Best Display Manager (BDM)
 Privilege-separated Linux display manager for Wayland and X11 desktops
 with a GTK4 layer-shell greeter and embedded Lua 5.4 plugin engine.
EOF

cat > "$STAGE/DEBIAN/conffiles" <<EOF
/etc/bdm/config.toml
/etc/bdm/greeter-hyprland.conf
/etc/bdm/greeter-hyprland.lua
/etc/pam.d/bdm
EOF

cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v systemd-sysusers >/dev/null 2>&1; then
    systemd-sysusers /usr/lib/sysusers.d/bdm.conf || true
fi
if id greeter >/dev/null 2>&1; then
    usermod -d /var/lib/bdm/greeter greeter >/dev/null 2>&1 || true
fi
if command -v systemd-tmpfiles >/dev/null 2>&1; then
    systemd-tmpfiles --create /usr/lib/tmpfiles.d/bdm.conf || true
fi
if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
fi
echo "To enable BDM as your display manager: sudo systemctl enable --force bdm.service"
EOF
chmod 755 "$STAGE/DEBIAN/postinst"

mkdir -p "$ROOT_DIR/dist"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT"
rm -rf "$STAGE"
echo "Built $OUT"

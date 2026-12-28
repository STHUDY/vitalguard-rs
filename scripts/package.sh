#!/usr/bin/env bash
#
# Build installable packages for vitalguard-rs-gui:
#   arch   : Arch Linux / pacman (.pkg.tar.zst, via makepkg)
#   deb    : Debian / Ubuntu (.deb; dpkg-deb or ar+tar fallback)
#   binary : plain binary + tarball (binary, assets, installer script)
#
# Usage: scripts/package.sh [FORMAT...] [--output DIR] [--release N] [--no-build]

set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

FORMATS=()
OUT_DIR="dist"
RELEASE=1
BUILD=1

usage() {
    cat <<'USAGE'
Usage: scripts/package.sh [FORMAT...] [OPTIONS]

Formats (default: arch deb binary):
  arch      Arch Linux / pacman package (.pkg.tar.zst, needs makepkg)
  deb       Debian / Ubuntu package (.deb; dpkg-deb or ar+tar fallback)
  binary    standalone binary + tarball with assets and desktop installer

Options:
  --output <DIR>      Output directory (default: dist)
  --release <N>       Package release / iteration (default: 1)
  --no-build          Reuse existing target/release/vitalguard-rs-gui
  -h, --help       Show this help
USAGE
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        --output) [[ $# -ge 2 ]] || { echo "error: --output needs a value" >&2; exit 1; }; OUT_DIR="$2"; shift 2 ;;
        --output=*) OUT_DIR="${1#*=}"; shift ;;
        --release) [[ $# -ge 2 ]] || { echo "error: --release needs a value" >&2; exit 1; }; RELEASE="$2"; shift 2 ;;
        --release=*) RELEASE="${1#*=}"; shift ;;
        --no-build) BUILD=0; shift ;;
        arch|deb|binary) FORMATS+=("$1"); shift ;;
        *) echo "error: unknown argument: $1" >&2; usage >&2; exit 1 ;;
    esac
done
[[ ${#FORMATS[@]} -gt 0 ]] || FORMATS=(arch deb binary)

if [[ "$BUILD" -eq 1 ]]; then
    echo "==> Building release binary"
    cargo build --release --locked
fi
BINARY="$ROOT/target/release/vitalguard-rs-gui"
[[ -x "$BINARY" ]] || { echo "error: binary not found: $BINARY" >&2; exit 1; }

VERSION="$(awk -F'"' '/^version = /{print $2; exit}' "$ROOT/Cargo.toml")"
[[ -n "$VERSION" ]] || { echo "error: failed to read version from Cargo.toml" >&2; exit 1; }
HOST_ARCH="$(uname -m)"
case "$HOST_ARCH" in
    x86_64) ARCH_ARCH=x86_64; BIN_ARCH=x86_64; DEB_ARCH=amd64 ;;
    aarch64) ARCH_ARCH=aarch64; BIN_ARCH=aarch64; DEB_ARCH=arm64 ;;
    *) ARCH_ARCH="$HOST_ARCH"; BIN_ARCH="$HOST_ARCH"; DEB_ARCH="$HOST_ARCH" ;;
esac

if [[ "$OUT_DIR" != /* ]]; then OUT_DIR="$ROOT/$OUT_DIR"; fi
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/vitalguard-rs-gui-pkg.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

STAGE="$WORK/assets"
mkdir -p "$STAGE/icons"
cp "$BINARY" "$STAGE/vitalguard-rs-gui"
chmod 0755 "$STAGE/vitalguard-rs-gui"
for size in 16 32 48 64 128 256; do
    cp "$ROOT/assets/icon-$size.png" "$STAGE/icons/icon-$size.png"
done
cp "$ROOT/assets/icon.png" "$STAGE/icons/icon-512.png"
cp "$ROOT/assets/icon.svg" "$STAGE/icons/icon.svg"
cp "$ROOT/assets/vitalguard-rs-gui.desktop" "$STAGE/vitalguard-rs-gui.desktop"
cp "$ROOT/README.md" "$ROOT/LICENSE" "$STAGE/"

DESC="Native desktop GUI for vitalguard-rs using Iced"
MAINTAINER="Vitalguard Maintainers <maintainers@vitalguard-rs.invalid>"

install_icons() {
    local dest_root="$1"
    local icons="$dest_root/usr/share/icons/hicolor"
    local size
    for size in 16 32 48 64 128 256; do
        install -Dm644 "$STAGE/icons/icon-$size.png" "$icons/${size}x${size}/apps/vitalguard-rs-gui.png"
    done
    install -Dm644 "$STAGE/icons/icon-512.png" "$icons/512x512/apps/vitalguard-rs-gui.png"
    install -Dm644 "$STAGE/icons/icon.svg" "$icons/scalable/apps/vitalguard-rs-gui.svg"
}

build_arch() {
    command -v makepkg >/dev/null 2>&1 || { echo "error: makepkg not found" >&2; exit 1; }
    [[ "$(id -u)" -ne 0 ]] || { echo "error: makepkg must not run as root" >&2; exit 1; }
    echo "==> Building Arch package (.pkg.tar.zst)"
    local work="$WORK/arch"
    mkdir -p "$work"
    cp "$STAGE/vitalguard-rs-gui" "$work/"
    cp "$STAGE/vitalguard-rs-gui.desktop" "$work/"
    cp "$STAGE/LICENSE" "$STAGE/README.md" "$work/"
    local sources=(vitalguard-rs-gui vitalguard-rs-gui.desktop LICENSE README.md)
    local icon
    for icon in "$STAGE"/icons/*; do
        local base
        base="$(basename "$icon")"
        cp "$icon" "$work/$base"
        sources+=("$base")
    done
    local quoted_sources="" quoted_sums="" f
    for f in "${sources[@]}"; do
        quoted_sources+="'$f' "
        quoted_sums+="'$(sha256sum "$work/$f" | awk '{print $1}')' "
    done
    cat >"$work/vitalguard-rs-gui.install" <<'INST'
post_install() {
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
    update-desktop-database -q /usr/share/applications 2>/dev/null || true
}
post_upgrade() {
    post_install
}
INST
    cat >"$work/PKGBUILD" <<PKGBUILD
pkgname=vitalguard-rs-gui
pkgver=$VERSION
pkgrel=$RELEASE
pkgdesc="$DESC"
arch=('$ARCH_ARCH')
license=('Apache-2.0')
depends=('vitalguard-rs' 'glibc' 'gcc-libs')
install='vitalguard-rs-gui.install'
options=('strip' '!debug')
source=($quoted_sources)
sha256sums=($quoted_sums)

package() {
  install -Dm755 "\$srcdir/vitalguard-rs-gui" "\$pkgdir/usr/bin/vitalguard-rs-gui"
  install -Dm644 "\$srcdir/vitalguard-rs-gui.desktop" "\$pkgdir/usr/share/applications/vitalguard-rs-gui.desktop"
PKGBUILD
    for size in 16 32 48 64 128 256; do
        printf '  install -Dm644 "$srcdir/icon-%s.png" "$pkgdir/usr/share/icons/hicolor/%sx%s/apps/vitalguard-rs-gui.png"\n' "$size" "$size" "$size" >>"$work/PKGBUILD"
    done
    cat >>"$work/PKGBUILD" <<PKGBUILD
  install -Dm644 "\$srcdir/icon-512.png" "\$pkgdir/usr/share/icons/hicolor/512x512/apps/vitalguard-rs-gui.png"
  install -Dm644 "\$srcdir/icon.svg" "\$pkgdir/usr/share/icons/hicolor/scalable/apps/vitalguard-rs-gui.svg"
  install -Dm644 "\$srcdir/README.md" "\$pkgdir/usr/share/doc/vitalguard-rs-gui/README.md"
  install -Dm644 "\$srcdir/LICENSE" "\$pkgdir/usr/share/licenses/vitalguard-rs-gui/LICENSE"
}
PKGBUILD
    (
        cd "$work"
        PKGDEST="$OUT_DIR" PKGEXT=".pkg.tar.zst" \
            makepkg --force --nodeps --noconfirm --cleanbuild >/dev/null
    )
    local pkg="$OUT_DIR/vitalguard-rs-gui-${VERSION}-${RELEASE}-${ARCH_ARCH}.pkg.tar.zst"
    [[ -f "$pkg" ]] || { echo "error: Arch package not produced at $pkg" >&2; exit 1; }
    echo "==> Created $pkg"
}

build_deb() {
    echo "==> Building Debian package (.deb)"
    local tree="$WORK/deb/root"
    mkdir -p "$tree/DEBIAN" "$tree/usr/bin" "$tree/usr/share/applications" "$tree/usr/share/doc/vitalguard-rs-gui"
    install -Dm755 "$STAGE/vitalguard-rs-gui" "$tree/usr/bin/vitalguard-rs-gui"
    install -Dm644 "$STAGE/vitalguard-rs-gui.desktop" "$tree/usr/share/applications/vitalguard-rs-gui.desktop"
    install_icons "$tree"
    install -Dm644 "$STAGE/README.md" "$tree/usr/share/doc/vitalguard-rs-gui/README.md"
    install -Dm644 "$STAGE/LICENSE" "$tree/usr/share/doc/vitalguard-rs-gui/LICENSE"
    local installed_size
    installed_size="$(du -sk "$tree" | awk '{print $1}')"
    cat >"$tree/DEBIAN/control" <<CONTROL
Package: vitalguard-rs-gui
Version: ${VERSION}-${RELEASE}
Section: admin
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: ${MAINTAINER}
Installed-Size: ${installed_size}
Depends: vitalguard-rs, libc6, libgcc-s1 | libgcc1
Description: ${DESC}
 Native Iced desktop GUI for vitalguard-rs. Communicates with the daemon
 over a Unix domain socket and configures per-user notifications and
 protected processes.
CONTROL
    cat >"$tree/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
exit 0
POSTINST
    chmod 0755 "$tree/DEBIAN/postinst"
    (
        cd "$tree"
        find . -path ./DEBIAN -prune -o -type f -print0 \
            | sort -z | xargs -0 md5sum | sed 's#  \./#  #' >"$tree/DEBIAN/md5sums"
    )
    local deb="$OUT_DIR/vitalguard-rs-gui_${VERSION}-${RELEASE}_${DEB_ARCH}.deb"
    if command -v dpkg-deb >/dev/null 2>&1; then
        dpkg-deb --root-owner-group -Zxz --build "$tree" "$deb" >/dev/null
    else
        echo "==> dpkg-deb not found; building .deb with ar + tar fallback"
        local control_dir="$WORK/deb/control"
        mkdir -p "$control_dir"
        cp "$tree/DEBIAN/control" "$tree/DEBIAN/postinst" "$tree/DEBIAN/md5sums" "$control_dir/"
        chmod 0644 "$control_dir/control" "$control_dir/md5sums"
        chmod 0755 "$control_dir/postinst"
        echo "2.0" >"$WORK/deb/debian-binary"
        tar -C "$control_dir" --owner=0 --group=0 --numeric-owner -czf "$WORK/deb/control.tar.gz" .
        tar -C "$tree" --owner=0 --group=0 --numeric-owner --exclude=./DEBIAN -czf "$WORK/deb/data.tar.gz" .
        rm -f "$deb"
        (cd "$WORK/deb" && ar rcD "$deb" debian-binary control.tar.gz data.tar.gz)
    fi
    [[ -f "$deb" ]] || { echo "error: Debian package not produced at $deb" >&2; exit 1; }
    echo "==> Created $deb"
}

build_binary() {
    echo "==> Building plain binary and tarball"
    local name="vitalguard-rs-gui-${VERSION}-linux-${BIN_ARCH}"
    local dir="$WORK/binary/$name"
    mkdir -p "$dir/assets" "$dir/scripts"
    cp -a "$STAGE/vitalguard-rs-gui" "$dir/"
    cp -a "$ROOT/assets/icon.svg" "$ROOT/assets/icon.png" "$ROOT/assets/icon-16.png" \
        "$ROOT/assets/icon-32.png" "$ROOT/assets/icon-48.png" "$ROOT/assets/icon-64.png" \
        "$ROOT/assets/icon-128.png" "$ROOT/assets/icon-256.png" "$ROOT/assets/vitalguard-rs-gui.desktop" \
        "$dir/assets/"
    cp -a "$ROOT/scripts/install-desktop.sh" "$dir/scripts/"
    cp -a "$ROOT/README.md" "$ROOT/LICENSE" "$dir/"
    local raw="$OUT_DIR/$name"
    install -m0755 "$STAGE/vitalguard-rs-gui" "$raw"
    local tarball="$OUT_DIR/${name}.tar.gz"
    tar -C "$WORK/binary" --owner=0 --group=0 --numeric-owner -czf "$tarball" "$name"
    echo "==> Created $raw"
    echo "==> Created $tarball"
}

BUILT=0
for fmt in "${FORMATS[@]}"; do
    case "$fmt" in
        arch) build_arch; BUILT=$((BUILT + 1)) ;;
        deb) build_deb; BUILT=$((BUILT + 1)) ;;
        binary) build_binary; BUILT=$((BUILT + 1)) ;;
    esac
done
if [[ "$BUILT" -gt 0 ]]; then
    (
        cd "$OUT_DIR"
        find . -maxdepth 1 -type f ! -name 'SHA256SUMS' -printf '%f\n' | sort | xargs -r sha256sum >SHA256SUMS
    )
    echo "==> Wrote $OUT_DIR/SHA256SUMS"
fi
echo "==> Done. Artifacts in $OUT_DIR:"
ls -lh "$OUT_DIR"

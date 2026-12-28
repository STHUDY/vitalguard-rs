#!/usr/bin/env bash
#
# Build installable packages for vitalguard-rs:
#   - arch   : Arch Linux / pacman (.pkg.tar.zst, via makepkg)
#   - deb    : Debian / Ubuntu (.deb, via dpkg-deb or built-in ar+tar fallback)
#   - rpm    : Fedora / RHEL / Rocky / openSUSE (.rpm, via rpmbuild)
#   - binary : plain binary + self-contained tarball (linux-<arch>.tar.gz)
#
# Usage: scripts/package.sh [FORMAT...] [OPTIONS]
# Run `scripts/package.sh --help` for details.

set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

FORMATS=()
VERSION=""
ALLOW_MISSING=0
RELEASE="1"
TARGET=""
OUT_DIR="dist"
BUILD=1

usage() {
    cat <<'EOF'
Usage: scripts/package.sh [FORMAT...] [OPTIONS]

Formats (default: all):
  arch      Arch Linux / pacman package (.pkg.tar.zst, needs makepkg)
  deb       Debian / Ubuntu package (.deb; uses dpkg-deb if present,
            otherwise falls back to ar + tar)
  rpm       Fedora / RHEL / OpenSUSE package (.rpm, needs rpmbuild)
  binary    standalone binary + tarball with configs, locales and unit
  all       build every format supported on this host

Options:
  --version <VER>    Package version (default: [package].version in Cargo.toml)
  --release <N>      Package release / iteration (default: 1)
  --target <TRIPLE>  Cargo target triple (default: host)
  --no-build         Reuse an existing release binary (skip cargo build)
  --output <DIR>     Output directory (default: dist)
  -h, --help         Show this help

Notes:
  - Requires Rust/cargo unless --no-build is given.
  - `arch` uses makepkg and therefore must not be run as root.
  - `rpm` requires rpmbuild (Arch: `pacman -S rpm-tools`;
    Debian/Ubuntu: `apt install rpm`).
  - Packages are unsigned; sign them separately before publishing.
EOF
}

die() {
    echo "error: $*" >&2
    exit 1
}

info() {
    echo "==> $*"
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        --version)
            [[ $# -ge 2 ]] || die "--version requires a value"
            VERSION="$2"
            shift 2
            ;;
        --version=*)
            VERSION="${1#*=}"
            shift
            ;;
        --release)
            [[ $# -ge 2 ]] || die "--release requires a value"
            RELEASE="$2"
            shift 2
            ;;
        --release=*)
            RELEASE="${1#*=}"
            shift
            ;;
        --target)
            [[ $# -ge 2 ]] || die "--target requires a value"
            TARGET="$2"
            shift 2
            ;;
        --target=*)
            TARGET="${1#*=}"
            shift
            ;;
        --output)
            [[ $# -ge 2 ]] || die "--output requires a value"
            OUT_DIR="$2"
            shift 2
            ;;
        --output=*)
            OUT_DIR="${1#*=}"
            shift
            ;;
        --no-build)
            BUILD=0
            shift
            ;;
        -*) die "unknown option: $1 (see --help)" ;;
        arch|deb|rpm|binary)
            FORMATS+=("$1")
            shift
            ;;
        all)
            FORMATS+=("all")
            shift
            ;;
        *)
            die "unknown format: $1 (expected arch, deb, rpm, binary or all)"
            ;;
    esac
done

# Default to building all formats. Missing optional toolchains are skipped
# (with a warning) when building "all"; an explicitly named format must succeed.
if [[ ${#FORMATS[@]} -eq 0 ]]; then
    FORMATS=("all")
    ALLOW_MISSING=1
fi
for requested in "${FORMATS[@]}"; do
    [[ "$requested" == "all" ]] && ALLOW_MISSING=1
done

# Resolve "all" into a concrete de-duplicated list.
RESOLVED=()
add_format() {
    local f="$1" existing
    for existing in "${RESOLVED[@]+"${RESOLVED[@]}"}"; do
        [[ "$existing" == "$f" ]] && return 0
    done
    RESOLVED+=("$f")
}
for requested in "${FORMATS[@]}"; do
    if [[ "$requested" == "all" ]]; then
        add_format arch
        add_format deb
        add_format rpm
        add_format binary
    else
        add_format "$requested"
    fi
done
FORMATS=("${RESOLVED[@]}")

# Version from Cargo.toml when not provided.
if [[ -z "$VERSION" ]]; then
    VERSION="$(awk '
        /^\[package\]/ { in_pkg = 1; next }
        /^\[/ { in_pkg = 0 }
        in_pkg && /^version[[:space:]]*=/ {
            gsub(/"/, "", $3)
            print $3
            exit
        }
    ' "$ROOT/Cargo.toml")"
fi
[[ -n "$VERSION" ]] || die "could not determine version from Cargo.toml; pass --version"
[[ "$VERSION" =~ ^[0-9][0-9A-Za-z.+~-]*$ ]] || die "invalid version: $VERSION"
[[ "$RELEASE" =~ ^[0-9]+$ ]] || die "invalid release (must be an integer): $RELEASE"

# Architecture names.
HOST_ARCH="$(uname -m)"
RAW_ARCH="${TARGET%%-*}"
[[ -n "$RAW_ARCH" ]] || RAW_ARCH="$HOST_ARCH"
case "$RAW_ARCH" in
    x86_64|amd64)      DEB_ARCH="amd64";   RPM_ARCH="x86_64";  ARCH_ARCH="x86_64";  BIN_ARCH="x86_64" ;;
    aarch64|arm64)     DEB_ARCH="arm64";   RPM_ARCH="aarch64"; ARCH_ARCH="aarch64"; BIN_ARCH="aarch64" ;;
    armv7l|armv7*)     DEB_ARCH="armhf";   RPM_ARCH="armv7hl"; ARCH_ARCH="armv7h";  BIN_ARCH="armv7" ;;
    i386|i686)         DEB_ARCH="i386";    RPM_ARCH="i686";    ARCH_ARCH="i686";    BIN_ARCH="i686" ;;
    riscv64)           DEB_ARCH="riscv64"; RPM_ARCH="riscv64"; ARCH_ARCH="riscv64"; BIN_ARCH="riscv64" ;;
    *) die "unsupported architecture: $RAW_ARCH (use --target for cross-compiled binaries)" ;;
esac

# Build the release binary.
if [[ -n "$TARGET" ]]; then
    BIN_DIR="$ROOT/target/$TARGET/release"
    if [[ "$BUILD" -eq 1 ]]; then
        info "Building release binary for $TARGET"
        cargo build --release --locked --target "$TARGET"
    fi
else
    BIN_DIR="$ROOT/target/release"
    if [[ "$BUILD" -eq 1 ]]; then
        info "Building release binary for host ($HOST_ARCH)"
        cargo build --release --locked
    fi
fi
BINARY="$BIN_DIR/vitalguard-rs"
[[ -x "$BINARY" ]] || die "release binary not found: $BINARY (run without --no-build)"

# Output directory relative to caller's working directory if not absolute.
if [[ "$OUT_DIR" != /* ]]; then
    OUT_DIR="$ROOT/$OUT_DIR"
fi
mkdir -p "$OUT_DIR"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/vitalguard-rs-pkg.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# Shared asset staging (also reused by the binary tarball).
STAGE="$WORK/assets"
mkdir -p "$STAGE/config" "$STAGE/locales"
cp "$BINARY" "$STAGE/vitalguard-rs"
chmod 0755 "$STAGE/vitalguard-rs"
cp "$ROOT/config/10-system.toml" "$ROOT/config/20-desktop.toml" "$ROOT/config/README.md" "$STAGE/config/"
cp "$ROOT/locales/en.toml" "$ROOT/locales/zh-CN.toml" "$ROOT/locales/README.md" "$STAGE/locales/"
cp "$ROOT/packaging/vitalguard-rs.service" "$STAGE/vitalguard-rs.service"
cp "$ROOT/README.md" "$ROOT/LICENSE" "$STAGE/"
cp -a "$ROOT/docs" "$STAGE/docs"

DESC="Linux multi-resource keepalive and block I/O guard"
LONG_DESC="vitalguard-rs protects critical services (SSH, login, desktop) and
throttles heavy cgroups using cgroup v2, PSI, MemAvailable and CPU pressure.
It ships with survival guard, language packs (en, zh-CN) and example configs."
MAINTAINER="Vitalguard Maintainers <maintainers@vitalguard-rs.invalid>"

check_no_root() {
    if [[ "$(id -u)" -eq 0 ]]; then
        die "makepkg refuses to run as root; run the arch target as a regular user"
    fi
}

# ---------------------------------------------------------------------------
# Arch Linux / pacman package
# ---------------------------------------------------------------------------
build_arch() {
    command -v makepkg >/dev/null 2>&1 || die "makepkg not found; install base-devel (pacman target requires Arch Linux)"
    check_no_root

    info "Building Arch package (.pkg.tar.zst)"
    local work="$WORK/arch"
    mkdir -p "$work"
    cp "$STAGE/vitalguard-rs" "$work/vitalguard-rs"
    cp "$STAGE/vitalguard-rs.service" "$work/vitalguard-rs.service"
    cp "$STAGE/config/10-system.toml" "$work/10-system.toml"
    cp "$STAGE/config/20-desktop.toml" "$work/20-desktop.toml"
    cp "$STAGE/locales/en.toml" "$work/en.toml"
    cp "$STAGE/locales/zh-CN.toml" "$work/zh-CN.toml"
    cp "$STAGE/README.md" "$work/README.md"
    cp "$STAGE/LICENSE" "$work/LICENSE"

    cat >"$work/vitalguard-rs.install" <<'EOF'
post_install() {
    _vitalguard_install
}

post_upgrade() {
    _vitalguard_install
}

pre_remove() {
    if [ -d /run/systemd/system ]; then
        systemctl disable --now vitalguard-rs.service >/dev/null 2>&1 || true
    fi
}

post_remove() {
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload >/dev/null 2>&1 || true
    fi
}

_vitalguard_install() {
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload >/dev/null 2>&1 || true
        if systemctl enable vitalguard-rs.service >/dev/null 2>&1; then
            if systemctl is-active --quiet vitalguard-rs.service; then
                if systemctl restart vitalguard-rs.service >/dev/null 2>&1; then
                    echo "Enabled and restarted vitalguard-rs.service"
                else
                    echo "warning: enabled vitalguard-rs.service but restart failed; check journalctl -u vitalguard-rs" >&2
                fi
            elif systemctl start vitalguard-rs.service >/dev/null 2>&1; then
                echo "Enabled and started vitalguard-rs.service"
            else
                echo "warning: enabled vitalguard-rs.service but start failed; check journalctl -u vitalguard-rs" >&2
            fi
        fi
    fi
}
EOF

    local sources=(
        vitalguard-rs vitalguard-rs.service 10-system.toml 20-desktop.toml
        en.toml zh-CN.toml README.md LICENSE
    )
    local doc base f
    for doc in "$STAGE"/docs/*.md; do
        base="$(basename "$doc")"
        cp "$doc" "$work/doc-$base"
        sources+=("doc-$base")
    done
    local quoted_sources="" quoted_sums="" quoted_doc_installs=""
    for f in "${sources[@]}"; do
        quoted_sources+="'$f' "
        quoted_sums+="'$(sha256sum "$work/$f" | awk '{print $1}')' "
    done
    for doc in "$STAGE"/docs/*.md; do
        base="$(basename "$doc")"
        quoted_doc_installs+="  install -Dm644 \"\$srcdir/doc-$base\" \"\$pkgdir/usr/share/doc/vitalguard-rs/docs/$base\""$'\n'
    done

    {
        cat <<EOF
pkgname=vitalguard-rs
pkgver=$VERSION
pkgrel=$RELEASE
pkgdesc="$DESC"
arch=('$ARCH_ARCH')
license=('Apache-2.0')
depends=('glibc' 'gcc-libs')
optdepends=('libnotify: desktop notifications via notify-send')
backup=('etc/vitalguard-rs/10-system.toml' 'etc/vitalguard-rs/20-desktop.toml')
install='vitalguard-rs.install'
options=('strip' '!debug')
source=($quoted_sources)
sha256sums=($quoted_sums)

package() {
  install -Dm755 "\$srcdir/vitalguard-rs" "\$pkgdir/usr/bin/vitalguard-rs"
  install -Dm644 "\$srcdir/vitalguard-rs.service" "\$pkgdir/usr/lib/systemd/system/vitalguard-rs.service"
  install -Dm644 "\$srcdir/10-system.toml" "\$pkgdir/etc/vitalguard-rs/10-system.toml"
  install -Dm644 "\$srcdir/20-desktop.toml" "\$pkgdir/etc/vitalguard-rs/20-desktop.toml"
  install -Dm644 "\$srcdir/en.toml" "\$pkgdir/usr/share/vitalguard-rs/locales/en.toml"
  install -Dm644 "\$srcdir/zh-CN.toml" "\$pkgdir/usr/share/vitalguard-rs/locales/zh-CN.toml"
  install -Dm644 "\$srcdir/README.md" "\$pkgdir/usr/share/doc/vitalguard-rs/README.md"
  install -Dm644 "\$srcdir/LICENSE" "\$pkgdir/usr/share/licenses/vitalguard-rs/LICENSE"
${quoted_doc_installs}}
EOF
    } >"$work/PKGBUILD"

    (
        cd "$work"
        PKGDEST="$OUT_DIR" PKGEXT=".pkg.tar.zst" \
            makepkg --force --nodeps --noconfirm --cleanbuild >/dev/null
    )
    local pkg="$OUT_DIR/vitalguard-rs-${VERSION}-${RELEASE}-${ARCH_ARCH}.pkg.tar.zst"
    [[ -f "$pkg" ]] || die "Arch package was not produced at $pkg"
    info "Created $pkg"
}

# ---------------------------------------------------------------------------
# Debian / Ubuntu package
# ---------------------------------------------------------------------------
build_deb() {
    info "Building Debian package (.deb)"
    local tree="$WORK/deb/root"
    mkdir -p "$tree/DEBIAN" "$tree/usr/bin" "$tree/usr/share/vitalguard-rs/locales" \
        "$tree/usr/share/doc/vitalguard-rs" "$tree/etc/vitalguard-rs" \
        "$tree/lib/systemd/system"
    install -m0755 "$STAGE/vitalguard-rs" "$tree/usr/bin/vitalguard-rs"
    install -m0644 "$STAGE/vitalguard-rs.service" "$tree/lib/systemd/system/vitalguard-rs.service"
    install -m0644 "$STAGE/config/10-system.toml" "$tree/etc/vitalguard-rs/10-system.toml"
    install -m0644 "$STAGE/config/20-desktop.toml" "$tree/etc/vitalguard-rs/20-desktop.toml"
    install -m0644 "$STAGE/locales/en.toml" "$tree/usr/share/vitalguard-rs/locales/en.toml"
    install -m0644 "$STAGE/locales/zh-CN.toml" "$tree/usr/share/vitalguard-rs/locales/zh-CN.toml"
    install -m0644 "$STAGE/README.md" "$tree/usr/share/doc/vitalguard-rs/README.md"
    install -m0644 "$STAGE/LICENSE" "$tree/usr/share/doc/vitalguard-rs/LICENSE"
    install -d -m0755 "$tree/usr/share/doc/vitalguard-rs/docs"
    install -m0644 "$STAGE"/docs/*.md "$tree/usr/share/doc/vitalguard-rs/docs/"

    local installed_size
    installed_size="$(du -sk "$tree" | awk '{print $1}')"

    cat >"$tree/DEBIAN/control" <<EOF
Package: vitalguard-rs
Version: ${VERSION}-${RELEASE}
Section: admin
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: ${MAINTAINER}
Installed-Size: ${installed_size}
Depends: libc6, libgcc-s1 | libgcc1
Recommends: libnotify-bin
Description: ${DESC}
 vitalguard-rs protects critical services (SSH, login, desktop) and
 throttles heavy cgroups using cgroup v2, PSI, MemAvailable and CPU
 pressure. It ships with survival guard, language packs (en, zh-CN)
 and example configs.
EOF

    cat >"$tree/DEBIAN/conffiles" <<'EOF'
/etc/vitalguard-rs/10-system.toml
/etc/vitalguard-rs/20-desktop.toml
EOF

    cat >"$tree/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ] && [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
    if systemctl enable vitalguard-rs.service >/dev/null 2>&1; then
        if systemctl is-active --quiet vitalguard-rs.service; then
            if systemctl restart vitalguard-rs.service >/dev/null 2>&1; then
                echo "Enabled and restarted vitalguard-rs.service"
            else
                echo "warning: enabled vitalguard-rs.service but restart failed; check journalctl -u vitalguard-rs" >&2
            fi
        elif systemctl start vitalguard-rs.service >/dev/null 2>&1; then
            echo "Enabled and started vitalguard-rs.service"
        else
            echo "warning: enabled vitalguard-rs.service but start failed; check journalctl -u vitalguard-rs" >&2
        fi
    fi
fi
exit 0
EOF
    chmod 0755 "$tree/DEBIAN/postinst"

    cat >"$tree/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "remove" ] && [ -d /run/systemd/system ]; then
    systemctl disable --now vitalguard-rs.service >/dev/null 2>&1 || true
fi
exit 0
EOF
    chmod 0755 "$tree/DEBIAN/prerm"

    cat >"$tree/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
fi
exit 0
EOF
    chmod 0755 "$tree/DEBIAN/postrm"

    # md5sums for dpkg integrity tracking.
    (
        cd "$tree"
        find . -path ./DEBIAN -prune -o -type f -print0 \
            | sort -z \
            | xargs -0 md5sum \
            | sed 's#  \./#  #' >"$tree/DEBIAN/md5sums"
    )

    local deb="$OUT_DIR/vitalguard-rs_${VERSION}-${RELEASE}_${DEB_ARCH}.deb"
    if command -v dpkg-deb >/dev/null 2>&1; then
        dpkg-deb --root-owner-group -Zxz --build "$tree" "$deb" >/dev/null
    else
        info "dpkg-deb not found; building .deb with ar + tar fallback"
        local control_dir="$WORK/deb/control"
        mkdir -p "$control_dir"
        cp "$tree/DEBIAN/control" "$tree/DEBIAN/conffiles" \
            "$tree/DEBIAN/postinst" "$tree/DEBIAN/prerm" "$tree/DEBIAN/postrm" \
            "$tree/DEBIAN/md5sums" "$control_dir/"
        chmod 0644 "$control_dir/control" "$control_dir/conffiles" "$control_dir/md5sums"
        chmod 0755 "$control_dir/postinst" "$control_dir/prerm" "$control_dir/postrm"
        echo "2.0" >"$WORK/deb/debian-binary"
        tar -C "$control_dir" --owner=0 --group=0 --numeric-owner -czf "$WORK/deb/control.tar.gz" .
        tar -C "$tree" --owner=0 --group=0 --numeric-owner --exclude=./DEBIAN -czf "$WORK/deb/data.tar.gz" .
        rm -f "$deb"
        (
            cd "$WORK/deb"
            ar rcD "$deb" debian-binary control.tar.gz data.tar.gz
        )
    fi
    [[ -f "$deb" ]] || die "Debian package was not produced at $deb"
    info "Created $deb"
}

# ---------------------------------------------------------------------------
# RPM package (yum / dnf compatible)
# ---------------------------------------------------------------------------
build_rpm() {
    command -v rpmbuild >/dev/null 2>&1 || die "rpmbuild not found; install rpm-tools (Arch) or rpm (Debian/Fedora/etc.)"
    info "Building RPM package (.rpm)"
    local work="$WORK/rpm"
    mkdir -p "$work"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}

    local spec="$work/SPECS/vitalguard-rs.spec"
    local rpm_doc_files="" doc
    for doc in "$STAGE"/docs/*.md; do
        rpm_doc_files+="/usr/share/doc/vitalguard-rs/docs/$(basename "$doc")"$'\n'
    done
    cat >"$spec" <<EOF
Name: vitalguard-rs
Version: ${VERSION}
Release: ${RELEASE}
Summary: ${DESC}
License: Apache-2.0
BuildArch: ${RPM_ARCH}
Recommends: libnotify
%global debug_package %{nil}
%global _build_id_links none

%description
vitalguard-rs protects critical services (SSH, login, desktop) and
throttles heavy cgroups using cgroup v2, PSI, MemAvailable and CPU
pressure. It ships with survival guard, language packs (en, zh-CN)
and example configs.

%prep
# Prebuilt binary: nothing to prepare.

%build
# Prebuilt binary: nothing to build.

%install
install -Dm755 "${STAGE}/vitalguard-rs" "%{buildroot}%{_bindir}/vitalguard-rs"
install -Dm644 "${STAGE}/vitalguard-rs.service" "%{buildroot}/usr/lib/systemd/system/vitalguard-rs.service"
install -Dm644 "${STAGE}/config/10-system.toml" "%{buildroot}/etc/vitalguard-rs/10-system.toml"
install -Dm644 "${STAGE}/config/20-desktop.toml" "%{buildroot}/etc/vitalguard-rs/20-desktop.toml"
install -Dm644 "${STAGE}/locales/en.toml" "%{buildroot}/usr/share/vitalguard-rs/locales/en.toml"
install -Dm644 "${STAGE}/locales/zh-CN.toml" "%{buildroot}/usr/share/vitalguard-rs/locales/zh-CN.toml"
install -Dm644 "${STAGE}/README.md" "%{buildroot}/usr/share/doc/vitalguard-rs/README.md"
install -Dm644 "${STAGE}/LICENSE" "%{buildroot}/usr/share/licenses/vitalguard-rs/LICENSE"
install -d -m0755 "%{buildroot}/usr/share/doc/vitalguard-rs/docs"
install -m0644 "${STAGE}"/docs/*.md "%{buildroot}/usr/share/doc/vitalguard-rs/docs/"

%files
%dir /etc/vitalguard-rs
%config(noreplace) /etc/vitalguard-rs/10-system.toml
%config(noreplace) /etc/vitalguard-rs/20-desktop.toml
/usr/bin/vitalguard-rs
/usr/lib/systemd/system/vitalguard-rs.service
%dir /usr/share/vitalguard-rs
%dir /usr/share/vitalguard-rs/locales
/usr/share/vitalguard-rs/locales/en.toml
/usr/share/vitalguard-rs/locales/zh-CN.toml
%dir /usr/share/doc/vitalguard-rs
/usr/share/doc/vitalguard-rs/README.md
%dir /usr/share/doc/vitalguard-rs/docs
${rpm_doc_files}%dir /usr/share/licenses/vitalguard-rs
/usr/share/licenses/vitalguard-rs/LICENSE

%post
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
    if systemctl enable vitalguard-rs.service >/dev/null 2>&1; then
        if systemctl is-active --quiet vitalguard-rs.service; then
            if systemctl restart vitalguard-rs.service >/dev/null 2>&1; then
                echo "Enabled and restarted vitalguard-rs.service"
            else
                echo "warning: enabled vitalguard-rs.service but restart failed; check journalctl -u vitalguard-rs" >&2
            fi
        elif systemctl start vitalguard-rs.service >/dev/null 2>&1; then
            echo "Enabled and started vitalguard-rs.service"
        else
            echo "warning: enabled vitalguard-rs.service but start failed; check journalctl -u vitalguard-rs" >&2
        fi
    fi
fi

%preun
if [ "\$1" -eq 0 ] && [ -d /run/systemd/system ]; then
    systemctl disable --now vitalguard-rs.service >/dev/null 2>&1 || :
fi

%postun
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
fi
EOF

    rpmbuild -bb --quiet \
        --define "_topdir $work" \
        --define "_sourcedir $STAGE" \
        "$spec" >/dev/null
    local built
    built="$(find "$work/RPMS" -type f -name 'vitalguard-rs-*.rpm' | head -n 1)"
    [[ -n "$built" ]] || die "rpmbuild did not produce an RPM"
    local rpm="$OUT_DIR/$(basename "$built")"
    cp "$built" "$rpm"
    info "Created $rpm"
}

# ---------------------------------------------------------------------------
# Plain binary + tarball
# ---------------------------------------------------------------------------
build_binary() {
    info "Building plain binary and tarball"
    local name="vitalguard-rs-${VERSION}-linux-${BIN_ARCH}"
    local dir="$WORK/binary/$name"
    mkdir -p "$dir"
    cp -a "$STAGE/." "$dir/"

    # Standalone executable for users who only want the binary.
    local raw="$OUT_DIR/vitalguard-rs-${VERSION}-linux-${BIN_ARCH}"
    install -m0755 "$STAGE/vitalguard-rs" "$raw"

    local tarball="$OUT_DIR/${name}.tar.gz"
    tar -C "$WORK/binary" --owner=0 --group=0 --numeric-owner -czf "$tarball" "$name"
    info "Created $raw"
    info "Created $tarball"
}

# ---------------------------------------------------------------------------
# Build requested formats
# ---------------------------------------------------------------------------
BUILT_COUNT=0
SKIPPED=()

for f in "${FORMATS[@]}"; do
    case "$f" in
        arch)
            if ! command -v makepkg >/dev/null 2>&1; then
                if [[ "$ALLOW_MISSING" -eq 1 ]]; then
                    echo "warning: skipping arch package: makepkg not found" >&2
                    SKIPPED+=("arch (makepkg missing)")
                    continue
                fi
                die "makepkg not found; Arch package requires makepkg (base-devel)"
            fi
            build_arch
            BUILT_COUNT=$((BUILT_COUNT + 1))
            ;;
        deb)
            build_deb
            BUILT_COUNT=$((BUILT_COUNT + 1))
            ;;
        rpm)
            if ! command -v rpmbuild >/dev/null 2>&1; then
                if [[ "$ALLOW_MISSING" -eq 1 ]]; then
                    echo "warning: skipping rpm package: rpmbuild not found (install rpm-tools or rpm)" >&2
                    SKIPPED+=("rpm (rpmbuild missing)")
                    continue
                fi
                die "rpmbuild not found; install rpm-tools (Arch) or rpm (Debian/Fedora/etc.)"
            fi
            build_rpm
            BUILT_COUNT=$((BUILT_COUNT + 1))
            ;;
        binary)
            build_binary
            BUILT_COUNT=$((BUILT_COUNT + 1))
            ;;
        *)
            die "unknown format: $f"
            ;;
    esac
done

# Checksums for everything produced in this run / present in output dir.
if [[ "$BUILT_COUNT" -gt 0 ]]; then
    (
        cd "$OUT_DIR"
        rm -f SHA256SUMS
        find . -maxdepth 1 -type f ! -name 'SHA256SUMS' -printf '%f\n' \
            | sort \
            | xargs -r sha256sum >SHA256SUMS
    )
    info "Wrote $OUT_DIR/SHA256SUMS"
fi

echo
info "Done. Artifacts in $OUT_DIR:"
ls -lh "$OUT_DIR"
if [[ ${#SKIPPED[@]} -gt 0 ]]; then
    echo
    echo "Skipped (install missing tools to enable):"
    for s in "${SKIPPED[@]}"; do
        echo "  - $s"
    done
fi

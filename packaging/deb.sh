#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Builds a Debian package (Pop!_OS / Ubuntu 24.04 and later) from the
# release binary: target/debian/cosmic-ext-postnova_<version>_<arch>.deb
#
#   just deb            # or: packaging/deb.sh
#   sudo apt install ./target/debian/cosmic-ext-postnova_*.deb

set -euo pipefail

cd "$(dirname "$0")/.."

name=cosmic-ext-postnova
appid=io.github.satyakommula96.Postnova
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
arch=$(dpkg --print-architecture)
out=target/debian
stage="$out/${name}_${version}_${arch}"

cargo build --profile dist --locked -p "$name" -p "$name-applet"

rm -rf "$stage"
just rootdir="$stage" target-dir=target/dist install
strip --strip-unneeded "$stage/usr/bin/$name" "$stage/usr/bin/$name-applet"
install -Dm0644 LICENSE "$stage/usr/share/doc/$name/copyright"

installed_kb=$(du -sk "$stage/usr" | cut -f1)
mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<EOF
Package: $name
Version: $version
Architecture: $arch
Maintainer: Satya Kommula <satyakommula96@gmail.com>
Installed-Size: $installed_kb
Depends: libc6 (>= 2.39), libgcc-s1, libfontconfig1, libdbus-1-3, libxkbcommon0
Recommends: gnome-keyring | kwalletmanager | keepassxc, pipewire-bin | pulseaudio-utils, gnupg, gpgsm
Replaces: cosmic-mail
Conflicts: cosmic-mail
Provides: cosmic-mail
Section: mail
Priority: optional
Homepage: https://github.com/satyakommula96/cosmic-ext-postnova
Description: Email client for the COSMIC(TM) desktop
 A native mail client built with libcosmic: IMAP sync with push (IDLE),
 SMTP sending, Gmail and Microsoft sign-in, conversations, full-text
 search, and HTML email drawn by a built-in Rust renderer with remote
 images blocked until allowed.
 .
 Passwords are kept in the desktop keyring (Secret Service), so a keyring
 such as gnome-keyring must be running.
 .
 Formerly called COSMIC Mail; data from it is moved over on first start.
 .
 Includes a panel applet with the unread count (Settings > Desktop >
 Panel > Applets).
EOF

dpkg-deb --root-owner-group --build "$stage" "$out/${name}_${version}_${arch}.deb"
echo "Built $out/${name}_${version}_${arch}.deb"

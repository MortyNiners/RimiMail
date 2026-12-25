#!/bin/sh
# Face pachetul .deb în dist/, pentru versiunea de Ubuntu sau Debian pe care rulează.
# Nu cere drepturi de administrator și nu instalează nimic.
set -eu
cd "$(dirname -- "$0")/../.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
arch=$(dpkg --print-architecture)
maintainer=${MAINTAINER:-RimiMail <94748118+MortyNiners@users.noreply.github.com>}
name=rimimail_$version-1_$arch.deb

for library in "gtk4 >= 4.14" "libadwaita-1 >= 1.7" "webkitgtk-6.0 >= 2.50" "pango >= 1.56" sqlite3; do
    pkg-config --exists "$library" || {
        echo "Lipsește $library. Instalează:" >&2
        echo "  sudo apt install build-essential cmake pkg-config python3 libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev libsqlite3-dev" >&2
        exit 1
    }
done

packaging/build-release.sh > /dev/null
program=${CARGO_TARGET_DIR:-$PWD/target/package}/release/rimimail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
umask 022
mkdir "$root"
DESTDIR=$root PREFIX=/usr packaging/install.sh "$program"

doc=$root/usr/share/doc/rimimail
install -d "$doc"
gzip -9n "$root/usr/share/man/man1/rimimail.1"
packaging/licenses.py > "$work/THIRD-PARTY.txt"
gzip -9n < "$work/THIRD-PARTY.txt" > "$doc/THIRD-PARTY.txt.gz"
# Data versiunii, ca două compilări ale aceluiași cod să dea același pachet.
stamp=${SOURCE_DATE_EPOCH:-$(date -u -d "$(sed -n 's/.*<release version="[^"]*" date="\([^"]*\)".*/\1/p' data/io.github.mortyniners.RimiMail.metainfo.xml | head -n 1)" +%s)}
export SOURCE_DATE_EPOCH="$stamp"
printf 'rimimail (%s-1) unstable; urgency=medium\n\n  * Version %s.\n\n -- %s  %s\n' \
    "$version" "$version" "$maintainer" "$(LC_ALL=C date -uR -d "@$stamp")" | gzip -9n > "$doc/changelog.Debian.gz"
{
    cat <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: RimiMail
Source: https://github.com/MortyNiners/RimiMail
Comment: The Rust libraries compiled into the program and their licences are listed
 in /usr/share/doc/rimimail/THIRD-PARTY.txt.gz.

Files: *
Copyright: 2026 The RimiMail authors
License: GPL-3.0-or-later
 This program is free software: you can redistribute it and/or modify it under
 the terms of the GNU General Public License as published by the Free Software
 Foundation, either version 3 of the License, or (at your option) any later
 version.
 .
 On Debian systems, the full text of the GNU General Public License version 3
 can be found in the file /usr/share/common-licenses/GPL-3.

Files: data/fonts/*
Copyright: 2016 The Inter Project Authors (https://github.com/rsms/inter)
License: OFL-1.1

Files: data/icons/scalable/actions/*
Copyright: 2026 Lucide Icons and Contributors
 2013-present Cole Bemis
License: ISC-and-Expat

EOF
    # Textul întreg: rândurile goale devin „ .”, restul primesc un spațiu în față.
    text() { sed -e 's/[[:space:]]*$//' -e 's/^$/./' -e 's/^/ /' "$1"; }
    echo "License: OFL-1.1"
    text data/licenses/Inter.txt
    echo
    echo "License: ISC-and-Expat"
    text data/licenses/Lucide.txt
} > "$doc/copyright"

# Bibliotecile de care are nevoie, cu versiunile lor, le află dpkg din program.
mkdir "$work/debian" "$root/DEBIAN"
printf 'Source: rimimail\n\nPackage: rimimail\nArchitecture: any\n' > "$work/debian/control"
libraries=$(cd "$work" && dpkg-shlibdeps -O -e root/usr/bin/rimimail | sed -n 's/^shlibs:Depends=//p')
[ -n "$libraries" ]
cat > "$root/DEBIAN/control" <<EOF
Package: rimimail
Version: $version-1
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $(du -k -s --apparent-size --exclude=DEBIAN "$root" | cut -f 1)
Depends: $libraries, ca-certificates, hicolor-icon-theme
Recommends: gnome-keyring | kwallet6, mesa-vulkan-drivers, xdg-desktop-portal
Suggests: gnome-shell-ubuntu-extensions
Provides: mail-reader
Homepage: https://github.com/MortyNiners/RimiMail
Section: mail
Priority: optional
Description: small and fast email client
 RimiMail keeps several email accounts (Gmail, iCloud, Yahoo or any IMAP
 server) in one calm place, together or one by one. It has three inbox
 layouts, search, filters, snoozing, notifications and an icon in the top bar.
 .
 HTML messages are shown as they were sent, without scripts or cookies.
 Passwords stay in the system keyring. The interface follows the language of
 the system, and another one can be chosen in the settings.
EOF
(cd "$root" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum > DEBIAN/md5sums)

mkdir -p dist
dpkg-deb --root-owner-group -Zxz --build "$root" "dist/$name" >&2
echo "dist/$name"
echo "Dacă foloseai o copie compilată de tine, închide-o (Ctrl+Q), apoi rulează o dată: rimimail --install"

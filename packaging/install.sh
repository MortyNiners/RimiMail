#!/bin/sh
# Pune la locul lor fișierele aplicației. O folosesc toate pachetele.
#   DESTDIR=rădăcina PREFIX=/usr packaging/install.sh programul-compilat
set -eu
[ $# -eq 1 ] || { echo "folosire: [DESTDIR=…] [PREFIX=/usr] $0 programul-compilat" >&2; exit 2; }
program=$1
prefix=${PREFIX:-/usr}
root=${DESTDIR:-}$prefix
source=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
id=io.github.mortyniners.RimiMail

install -Dm755 "$program" "$root/bin/rimimail"
install -Dm644 "$source/data/$id.desktop" "$root/share/applications/$id.desktop"
install -Dm644 "$source/data/$id.metainfo.xml" "$root/share/metainfo/$id.metainfo.xml"
install -Dm644 "$source/data/rimimail.1" "$root/share/man/man1/rimimail.1"
install -d "$root/share/dbus-1/services"
sed "s|/usr/bin/|$prefix/bin/|" "$source/data/$id.service" > "$root/share/dbus-1/services/$id.service"
chmod 644 "$root/share/dbus-1/services/$id.service"

icons=$root/share/icons/hicolor
install -Dm644 "$source/data/icons/scalable/apps/$id.svg" "$icons/scalable/apps/$id.svg"
install -Dm644 "$source/data/icons/symbolic/apps/$id-symbolic.svg" "$icons/symbolic/apps/$id-symbolic.svg"
for size in 48 64 128 256 512; do
    install -Dm644 "$source/data/icons/png/rimimail-$size.png" "$icons/${size}x$size/apps/$id.png"
done

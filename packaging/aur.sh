#!/bin/sh
# Pregătește în dist/aur/ ce se pune în AUR, după ce versiunea e publicată pe GitHub. Nu publică nimic.
#   packaging/aur.sh [arhiva cu surse, descărcată de la adresa din PKGBUILD]
# Are nevoie de containerul făcut de packaging/arch/build.sh.
set -eu
cd "$(dirname -- "$0")/.."
version=$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)
archive=${1:-dist/RimiMail-$version.tar.gz}
[ -f "$archive" ] || {
    echo "Lipsește $archive. Descarc-o cu:" >&2
    echo "  curl -fLo $archive https://github.com/MortyNiners/RimiMail/archive/refs/tags/v$version.tar.gz" >&2
    exit 1
}
tar -xzOf "$archive" "RimiMail-$version/Cargo.toml" | grep -qx "version = \"$version\"" || {
    echo "$archive nu are sursele versiunii $version" >&2
    exit 1
}

sum=$(sha256sum < "$archive" | cut -d ' ' -f 1)
mkdir -p dist/aur
sed "s/^sha256sums=.*/sha256sums=('$sum')/" packaging/arch/PKGBUILD > dist/aur/PKGBUILD
cp packaging/arch/LICENSE dist/aur/LICENSE
docker run --rm --interactive --pull never --network none --user build --workdir /tmp rimimail-arch-build \
    sh -c 'cat > PKGBUILD && makepkg --printsrcinfo' < dist/aur/PKGBUILD > dist/aur/.SRCINFO
grep -q "sha256sums = $sum" dist/aur/.SRCINFO
ls -A dist/aur

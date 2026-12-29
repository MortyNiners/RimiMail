#!/bin/sh
# Face pachetul Arch în dist/. Pe Arch folosește makepkg; în altă parte, un container Docker cu Arch,
# care descarcă bibliotecile necesare și nu schimbă nimic pe calculator.
set -eu
cd "$(dirname -- "$0")/../.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
[ "$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)" = "$version" ] || { echo "PKGBUILD are altă versiune decât Cargo.toml" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
file=rimimail-$version
stamp=${SOURCE_DATE_EPOCH:-$(date -u -d "$(sed -n 's/.*<release version="[^"]*" date="\([^"]*\)".*/\1/p' data/io.github.mortyniners.RimiMail.metainfo.xml | head -n 1)" +%s)}
export SOURCE_DATE_EPOCH="$stamp"
# Pachetul descărcat de pe pagina versiunilor nu e înnoit de nimeni, deci anunță singur.
export RIMIMAIL_UPDATES=on
tar --create --file "$work/$file.tar" --sort=name --mtime="@$stamp" --owner=0 --group=0 --numeric-owner --transform="s|^|RimiMail-$version/|" \
    Cargo.toml Cargo.lock build.rs LICENSE README.md src data tests-data \
    packaging/install.sh packaging/build-release.sh packaging/licenses.py
gzip -9n "$work/$file.tar"
sum=$(sha256sum "$work/$file.tar.gz" | cut -d ' ' -f 1)
sed "s/^sha256sums=.*/sha256sums=('$sum')/" packaging/arch/PKGBUILD > "$work/PKGBUILD"

if command -v makepkg >/dev/null; then
    (cd "$work" && makepkg --syncdeps --noconfirm)
else
    command -v docker >/dev/null || { echo "E nevoie de Arch (makepkg) sau de Docker." >&2; exit 1; }
    docker build --tag rimimail-arch-build - >&2 <<'EOF'
FROM archlinux:base-devel
RUN pacman -Syu --noconfirm --needed ca-certificates cargo cmake gtk4 libadwaita namcap python sqlite webkitgtk-6.0 && pacman -Scc --noconfirm
RUN useradd --create-home build
EOF
    # Containerul primește doar dosarul de lucru, prin copiere, nu și proiectul.
    box=$(docker create --env SOURCE_DATE_EPOCH --env RIMIMAIL_UPDATES \
        --env RIMIMAIL_MICROSOFT_ID --env RIMIMAIL_GOOGLE_ID --env RIMIMAIL_GOOGLE_SECRET --workdir /home/build/work rimimail-arch-build sh -ec '
        chown -R build .
        runuser -u build -- sh -ec "makepkg --noconfirm; namcap PKGBUILD ./*.pkg.tar.zst"
        # Altfel s-ar copia înapoi și câțiva GB de fișiere intermediare.
        rm -rf src pkg')
    trap 'docker rm --force "$box" >/dev/null; rm -rf "$work"' EXIT
    docker cp "$work/." "$box:/home/build/work"
    docker start --attach "$box" >&2
    docker cp "$box:/home/build/work/." "$work"
fi

mkdir -p dist/arch
cp "$work"/PKGBUILD "$work/$file.tar.gz" "$work"/*.pkg.tar.zst dist/arch/
ls dist/arch/*.pkg.tar.zst
echo "Dacă foloseai o copie compilată de tine, închide-o (Ctrl+Q), apoi rulează o dată: rimimail --install"

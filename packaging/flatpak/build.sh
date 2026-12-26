#!/bin/sh
# Face pachetul .flatpak în dist/. Compilează în Sdk-ul GNOME, cu Rust de pe calculator, și nu instalează nimic.
set -eu
cd "$(dirname -- "$0")/../.."
id=io.github.mortyniners.RimiMail
manifest=packaging/flatpak/$id.yml
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
gnome=$(sed -n "s/^runtime-version: '\(.*\)'/\1/p" "$manifest")
arch=$(uname -m)

command -v flatpak-builder >/dev/null || { echo "Lipsește flatpak-builder." >&2; exit 1; }
flatpak info "org.gnome.Sdk//$gnome" >/dev/null 2>&1 && flatpak info "org.gnome.Platform//$gnome" >/dev/null 2>&1 || {
    echo "Lipsește GNOME $gnome. Instalează:" >&2
    echo "  flatpak install flathub org.gnome.Platform//$gnome org.gnome.Sdk//$gnome" >&2
    exit 1
}

work=$PWD/target/flatpak
rm -rf "$work/box" "$work/files" "$work/repo"
mkdir -p "$work/files/packaging" "$work/cargo/registry" "$work/build" dist

# Compilarea nu are internet, deci bibliotecile se descarcă înainte.
cargo fetch --locked --target "$arch-unknown-linux-gnu" >&2
flatpak build-init "$work/box" "$id" org.gnome.Sdk org.gnome.Platform "$gnome"
# Pachetul descărcat de pe pagina versiunilor nu e înnoit de nimeni, deci anunță singur.
export RIMIMAIL_UPDATES=on
# Identificatorii RIMIMAIL_* trec printr-o țeavă, ca să nu se vadă în lista de procese.
env -0 | grep -z '^RIMIMAIL_' | flatpak build --env-fd=3 --nofilesystem=host \
    --bind-mount=/run/build/rimimail="$PWD" \
    --bind-mount=/run/build/target="$work/build" \
    --bind-mount=/run/build/cargo="$work/cargo" \
    --bind-mount=/run/build/cargo/registry="${CARGO_HOME:-$HOME/.cargo}/registry" \
    --bind-mount=/run/build/rust="$(rustc --print sysroot)" \
    --build-dir=/run/build/rimimail \
    --env=CARGO_HOME=/run/build/cargo --env=CARGO_TARGET_DIR=/run/build/target --env=CARGO_ARGS=--offline \
    ${CARGO_BUILD_JOBS:+--env=CARGO_BUILD_JOBS="$CARGO_BUILD_JOBS"} \
    "$work/box" sh -c 'PATH=/run/build/rust/bin:$PATH exec packaging/build-release.sh' 3<&0 </dev/null >&2

program=$work/build/release/rimimail
if grep -qaF -e "$HOME" -e "$PWD" "$program"; then
    echo "Programul conține căi de pe acest calculator." >&2
    exit 1
fi
cp "$program" LICENSE "$work/files/"
cp -r data "$work/files/"
cp packaging/install.sh "$work/files/packaging/"
packaging/licenses.py > "$work/files/THIRD-PARTY.txt"

# Data versiunii, ca două compilări ale aceluiași cod să dea același pachet.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(date -u -d "$(sed -n 's/.*<release version="[^"]*" date="\([^"]*\)".*/\1/p' "data/$id.metainfo.xml" | head -n 1)" +%s)}
export SOURCE_DATE_EPOCH
# Fără rofiles-fuse, care nu pornește pe orice disc; apăra doar o memorie de compilare pe care nu o folosim.
flatpak-builder --disable-rofiles-fuse --disable-cache --force-clean --state-dir="$work/state" --repo="$work/repo" "$work/app" "$manifest" >&2
bundle=dist/rimimail-$version-$arch.flatpak
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo "$work/repo" "$bundle" "$id" stable
echo "$bundle"

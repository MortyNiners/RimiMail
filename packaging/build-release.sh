#!/bin/sh
# Compilează programul pentru un pachet: fără căile de pe calculatorul care îl compilează.
# Scrie pe ultimul rând locul programului.
set -eu
cd "$(dirname -- "$0")/.."
target=${CARGO_TARGET_DIR:-$PWD/target/package}
cargo_home=${CARGO_HOME:-$HOME/.cargo}
case $cargo_home in *[[:space:]]*) echo "CARGO_HOME nu poate conține spații: $cargo_home" >&2; exit 1 ;; esac
sep=$(printf '\037')
# Fără asta mesajele de eroare ar conține dosarul personal, deci și numele utilizatorului.
flags="--remap-path-prefix=$cargo_home=/cargo$sep--remap-path-prefix=$PWD=/rimimail"
for flag in ${RUSTFLAGS:-}; do flags="$flags$sep$flag"; done
export CARGO_ENCODED_RUSTFLAGS="$flags"
maps="-ffile-prefix-map=$cargo_home=/cargo"
CFLAGS="${CFLAGS:-} $maps" CXXFLAGS="${CXXFLAGS:-} $maps" CARGO_TARGET_DIR="$target" \
    cargo build --release --locked ${CARGO_ARGS:-} >&2
echo "$target/release/rimimail"

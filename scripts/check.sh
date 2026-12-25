#!/bin/sh
# Verifică proiectul: scripturi, versiuni, fișierele pentru sistem, clippy, teste și traduceri.
#   scripts/check.sh                 verifică dosarul de lucru
#   scripts/check.sh --install-hook  verifică singur înainte de fiecare „git push”
set -eu
cd "$(dirname -- "$0")/.."

say() { printf '== %s\n' "$*"; }
stop() { echo "$*" >&2; exit 1; }

check() {
    say "scripturi"
    for script in scripts/*.sh packaging/*.sh packaging/*/*.sh; do sh -n "$script"; done
    python3 -c 'import ast, sys; ast.parse(open(sys.argv[1], encoding="utf-8").read())' packaging/licenses.py

    say "versiuni"
    metainfo=data/io.github.mortyniners.RimiMail.metainfo.xml
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
    same() { [ "$2" = "$version" ] || stop "$1 are versiunea „$2”, iar Cargo.toml „$version”"; }
    same PKGBUILD "$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)"
    same metainfo "$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' "$metainfo" | head -n 1)"
    same manualul "$(sed -n 's/^\.TH .*"RimiMail \([^"]*\)".*/\1/p' data/rimimail.1)"

    say "fișierele pentru sistem"
    if command -v appstreamcli >/dev/null; then appstreamcli validate --no-net "$metainfo"; else echo "sărit: lipsește appstreamcli"; fi
    if command -v desktop-file-validate >/dev/null; then
        desktop-file-validate data/io.github.mortyniners.RimiMail.desktop
    else
        echo "sărit: lipsește desktop-file-validate"
    fi

    say "clippy"
    cargo clippy --locked --all-targets -- -D warnings

    say "teste și traduceri"
    # Departe de sesiunea, setările și mesajele celui care verifică.
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR="$work" \
        XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" cargo test --locked
    say "totul e în regulă"
}

# Se verifică ce pleacă, nu dosarul de lucru. Git scrie câte un rând: ref local, commit, ref de pe server, commit.
push() {
    root=$PWD
    commits=$(while read -r _ sha _; do
        case $sha in *[!0]*) git rev-parse --verify --quiet "$sha^{commit}" || true ;; esac
    done | sort -u)
    for sha in $commits; do
        if ! git cat-file -e "$sha:scripts/check.sh" 2>/dev/null; then
            say "$sha: sărit, e dinainte de scripts/check.sh"
            continue
        fi
        say "$sha"
        rm -rf "$root/target/check"
        mkdir -p "$root/target/check"
        git archive --output="$root/target/check.tar" "$sha"
        # Cu data de acum (-m), altfel Cargo ar crede că fișierele schimbate sunt deja compilate.
        tar -xmf "$root/target/check.tar" -C "$root/target/check"
        rm "$root/target/check.tar"
        CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}" sh "$root/target/check/scripts/check.sh" </dev/null
        rm -rf "$root/target/check"
    done
}

install_hook() {
    hooks=$(git rev-parse --git-path hooks)
    hook=$hooks/pre-push
    text='#!/bin/sh
# Pus de scripts/check.sh --install-hook. Peste el se trece cu „git push --no-verify”.
script=$(git rev-parse --show-toplevel)/scripts/check.sh
[ ! -f "$script" ] || exec sh "$script" --push'
    if [ -e "$hook" ] || [ -L "$hook" ]; then
        [ "$(cat "$hook")" = "$text" ] || stop "Există deja alt $hook; nu l-am schimbat."
    fi
    mkdir -p "$hooks"
    printf '%s\n' "$text" > "$hook"
    chmod +x "$hook"
    echo "De acum, „git push” verifică întâi ce trimite."
}

case ${1:-} in
    '') check ;;
    --install-hook) install_hook ;;
    --push) push ;;
    *) stop "Folosire: scripts/check.sh [--install-hook]" ;;
esac

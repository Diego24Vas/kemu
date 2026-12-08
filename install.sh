#!/usr/bin/env bash
set -euo pipefail

# Ejecuta como usuario normal. Solo el gestor de paquetes usa sudo.
if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    echo 'Uso: ./install.sh [--plan]'
    echo 'Usa --plan para ver qué se instalaría sin hacer cambios.'
    exit 0
fi
if (( $# > 1 )) || [[ ${1:-} != "" && $1 != --plan ]]; then
    echo 'Uso: ./install.sh [--plan]' >&2
    exit 2
fi

cd -- "$(dirname -- "$0")"
if [[ ! -r /etc/os-release ]]; then
    echo 'Este instalador requiere Linux. Para Windows, consulta README.md.' >&2
    exit 1
fi
. /etc/os-release

# QEMU con interfaz gráfica, utilidades de disco, UEFI, TPM y preparación de ISO.
packages=(ca-certificates curl coreutils fontconfig swtpm xorriso)
case "${ID:-}" in
    ubuntu|debian|linuxmint|pop)
        packages+=(build-essential qemu-system-x86 qemu-system-gui qemu-utils ovmf)
        package_installed() {
            [[ $(dpkg-query -W -f='${db:Status-Status}' "$1" 2>/dev/null) == installed ]]
        }
        ;;
    fedora)
        packages+=(gcc qemu-system-x86 qemu-ui-gtk qemu-img edk2-ovmf)
        package_installed() { rpm -q "$1" >/dev/null 2>&1; }
        ;;
    arch|endeavouros|manjaro)
        packages+=(base-devel qemu-desktop edk2-ovmf)
        package_installed() { pacman -Q "$1" >/dev/null 2>&1; }
        ;;
    *)
        echo "Distribución no reconocida: ${ID:-desconocida}. Consulta README.md." >&2
        exit 1
        ;;
esac

missing=()
for package in "${packages[@]}"; do
    if ! package_installed "$package"; then
        missing+=("$package")
    fi
done

cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
install_root=${CARGO_INSTALL_ROOT:-"$cargo_home"}
export PATH="$cargo_home/bin:$PATH"
# Kemu usa los bloqueos de archivos disponibles desde Rust 1.89.
rust_version=$(rustc --version 2>/dev/null || true)
needs_rust=true
if [[ $rust_version =~ ^rustc\ ([0-9]+)\.([0-9]+) ]] &&
    (( BASH_REMATCH[1] > 1 || BASH_REMATCH[1] == 1 && BASH_REMATCH[2] >= 89 )) &&
    command -v cargo >/dev/null; then
    needs_rust=false
fi

echo "Kemu en ${PRETTY_NAME:-$ID}"
if (( ${#missing[@]} )); then
    echo "Paquetes que instalará el gestor del sistema: ${missing[*]}"
else
    echo 'Las dependencias del sistema ya están instaladas.'
fi
if "$needs_rust"; then
    echo 'Se instalará Rust estable con rustup (https://sh.rustup.rs).'
else
    echo "Se usará el compilador instalado: $rust_version"
fi
echo 'Se instalará JetBrainsMono Nerd Font Mono si hace falta.'
echo "Cargo compilará Kemu y lo instalará en $install_root/bin/kemu."
[[ ${1:-} != --plan ]] || exit 0

if (( EUID == 0 )); then
    echo 'Ejecuta ./install.sh con tu usuario normal.' >&2
    exit 1
fi
if (( ${#missing[@]} )); then
    case "$ID" in
        ubuntu|debian|linuxmint|pop)
            sudo apt-get update
            sudo apt-get install "${missing[@]}"
            ;;
        fedora) sudo dnf install "${missing[@]}" ;;
        arch|endeavouros|manjaro) sudo pacman -S --needed "${missing[@]}" ;;
    esac
fi

tmp_dir=$(mktemp -d)
trap 'rm -rf -- "$tmp_dir"' EXIT
cargo_cmd=(cargo)
if "$needs_rust"; then
    if command -v rustup >/dev/null; then
        rustup toolchain install stable --profile minimal
    else
        curl --proto '=https' --tlsv1.2 --fail --location --retry 2 \
            --output "$tmp_dir/rustup.sh" https://sh.rustup.rs
        sh "$tmp_dir/rustup.sh" -y --profile minimal --default-toolchain stable
        hash -r
    fi
    cargo_cmd=(rustup run stable cargo)
fi

family='JetBrainsMono Nerd Font Mono'
if [[ -z $(fc-list "$family" file) ]]; then
    family='JetBrainsMonoNL Nerd Font Mono'
    if [[ -z $(fc-list "$family" file) ]]; then
        font_file=JetBrainsMonoNLNerdFontMono-Regular.ttf
        font_dir="${XDG_DATA_HOME:-$HOME/.local/share}/fonts/kemu"
        echo 'Descargando Nerd Fonts v3.4.0 y comprobando SHA-256.'
        curl --proto '=https' --tlsv1.2 --fail --location --retry 2 \
            --output "$tmp_dir/$font_file" \
            "https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.4.0/patched-fonts/JetBrainsMono/NoLigatures/Regular/$font_file"
        printf '%s  %s\n' d83b5639f2a78e6d6da2cc2a7de4c2fc6817819a2199a6213790b3f7573710d1 \
            "$tmp_dir/$font_file" | sha256sum --check
        install -Dm644 -- "$tmp_dir/$font_file" "$font_dir/$font_file"
        fc-cache "$font_dir"
    fi
fi

echo 'Comprobando QEMU y las herramientas de virtualización.'
qemu-system-x86_64 --version
qemu-img --version
swtpm --version
xorriso -version

"${cargo_cmd[@]}" install --path . --locked --root "$install_root"
echo "Para ver los iconos, selecciona «$family» en el perfil de tu terminal."
echo 'Para abrir Kemu, ejecuta kemu.'
printf 'Si tu terminal no encuentra el comando, ejecuta %q\n' "$install_root/bin/kemu"

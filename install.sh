#!/usr/bin/env bash
set -euo pipefail

# Ejecuta como usuario normal. sudo se usa para paquetes y reglas del sistema.
if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    echo 'Uso: ./install.sh [--plan | --usb-only]'
    echo 'Usa --plan para ver qué se instalaría sin hacer cambios.'
    echo 'Usa --usb-only para configurar el acceso USB sin recompilar Kemu.'
    exit 0
fi
if (( $# > 1 )) || [[ ${1:-} != "" && $1 != --plan && $1 != --usb-only ]]; then
    echo 'Uso: ./install.sh [--plan | --usb-only]' >&2
    exit 2
fi

cd -- "$(dirname -- "$0")"
if [[ ! -r /etc/os-release ]]; then
    echo 'Este instalador requiere Linux. Para Windows, consulta README.md.' >&2
    exit 1
fi
. /etc/os-release

# QEMU con interfaz gráfica, utilidades de disco, UEFI, TPM y preparación de ISO.
usb_packages=(udisks2 util-linux)
packages=(ca-certificates curl coreutils fontconfig swtpm xorriso "${usb_packages[@]}")
case "${ID:-}" in
    ubuntu|debian|linuxmint|pop)
        packages+=(build-essential qemu-system-x86 qemu-system-gui qemu-utils ovmf)
        package_installed() {
            [[ $(dpkg-query -W -f='${db:Status-Status}' "$1" 2>/dev/null) == installed ]]
        }
        ;;
    fedora)
        usb_packages+=(qemu-device-usb-host)
        packages+=(qemu-device-usb-host)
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

if [[ ${1:-} == --usb-only ]]; then
    packages=("${usb_packages[@]}")
fi

missing=()
for package in "${packages[@]}"; do
    if ! package_installed "$package"; then
        missing+=("$package")
    fi
done

if [[ ${1:-} != --usb-only ]]; then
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
    echo 'Se configurará udev para el acceso USB de la sesión local activa.'
    [[ ${1:-} != --plan ]] || exit 0
fi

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
# Rule precedes 73-seat-late.rules so logind sets the device ACL for the active
# local session. Match storage-only devices, including BOT/UAS combinations.
usb_rule=71-kemu-usb-storage.rules
cat > "$tmp_dir/$usb_rule" <<'EOF'
SUBSYSTEM!="usb", GOTO="kemu_usb_end"
ENV{DEVTYPE}!="usb_device", GOTO="kemu_usb_end"
ACTION=="remove", GOTO="kemu_usb_end"
ENV{ID_USB_INTERFACES}=="", IMPORT{builtin}="usb_id"
ENV{ID_USB_INTERFACES}==":08????:|:08????:08????:", TAG+="uaccess"
LABEL="kemu_usb_end"
EOF
echo 'Configurando permisos USB para la sesión local activa.'
sudo install -Dm644 -- "$tmp_dir/$usb_rule" "/etc/udev/rules.d/$usb_rule"
sudo udevadm control --reload-rules
if ! sudo udevadm trigger --action=change --subsystem-match=usb \
    --property-match='ID_USB_INTERFACES=:08????:' \
    --property-match='ID_USB_INTERFACES=:08????:08????:'; then
    echo 'Para aplicar los permisos a una unidad ya conectada, vuelve a enchufarla.' >&2
fi
if [[ ${1:-} == --usb-only ]]; then
    echo 'Acceso USB configurado.'
    exit 0
fi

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

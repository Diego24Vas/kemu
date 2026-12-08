#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "$0")"
for tool in cargo rustc qemu-system-x86_64 qemu-img fc-list fc-cache; do
    if ! command -v "$tool" >/dev/null; then
        echo "Falta $tool. Consulta los requisitos de README.md." >&2
        exit 1
    fi
done

family='JetBrainsMono Nerd Font Mono'
if [[ -z $(fc-list "$family" file) ]] && [[ -n $(fc-list "JetBrainsMonoNL Nerd Font Mono" file) ]]; then
    family="JetBrainsMonoNL Nerd Font Mono"
fi
if [[ -z $(fc-list "$family" file) ]]; then
    font_dir="${XDG_DATA_HOME:-$HOME/.local/share}/fonts/kemu"
    mkdir -p -- "$font_dir"
    tmp=$(mktemp "$font_dir/.font-XXXXXX")
    trap 'rm -f -- "$tmp"' EXIT
    curl --fail --location --retry 2 --output "$tmp" \
        'https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.4.0/patched-fonts/JetBrainsMono/NoLigatures/Regular/JetBrainsMonoNLNerdFontMono-Regular.ttf'
    printf "%s  %s\n" d83b3639f2a78e6d6da2cc2a7de4c2fc6817819a2199a6213790b3f7573710d1 "$tmp" | sha256sum --check --status
    detected=$(fc-scan --format '%{family}' "$tmp")
    [[ $detected == *"JetBrainsMonoNL Nerd Font Mono"* ]] || { echo 'Fuente descargada inválida.' >&2; exit 1; }
    chmod 644 "$tmp"
    mv -- "$tmp" "$font_dir/JetBrainsMonoNLNerdFontMono-Regular.ttf"
    fc-cache "$font_dir"
    family='JetBrainsMonoNL Nerd Font Mono'
fi

cargo install --path rust --locked
echo "Selecciona «$family» en el perfil de tu terminal para ver los iconos."
if command -v kemu >/dev/null; then
    echo 'Ejecuta kemu para abrir el inventario.'
else
    echo 'Añade al PATH el directorio bin indicado por Cargo y ejecuta kemu.'
fi

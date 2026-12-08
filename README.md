# Kemu

Interfaz de terminal para instalar y administrar máquinas virtuales con QEMU. Incluye inventario, edición de recursos, gráficos en vivo y registros por máquina.

## Instalación rápida en Linux

Necesitas Rust estable con Cargo, QEMU para x86-64, qemu-img, Fontconfig y curl. Desde la raíz del repositorio ejecuta:

```sh
./install.sh
kemu
```

El instalador compila la versión fijada en Cargo.lock, instala el comando para tu usuario y detecta o instala una Nerd Font monoespaciada. Selecciona la familia que imprime el instalador en el perfil de **la terminal donde abres Kemu**. En una sesión SSH, selecciona la fuente en el equipo cliente. Si el shell no encuentra el comando, añade el directorio bin de Cargo al PATH (normalmente `~/.cargo/bin`).

## Windows

Instala Rust estable y QEMU, añade su carpeta de ejecutables al PATH y ejecuta `cargo install --path rust --locked` desde la raíz. Instala JetBrainsMono Nerd Font Mono y selecciónala en **Windows Terminal → Configuración → Perfil → Apariencia → Tipo de letra**. Abre otra terminal y ejecuta `kemu`. [Descarga de Nerd Fonts](https://www.nerdfonts.com/font-downloads)

## Primer uso

Pulsa **i** para instalar desde una ISO, **a** para importar un QCOW2 o **Enter** para ver una máquina existente. Pulsa **q** para salir. [Guía de Kemu](rust/README.md)

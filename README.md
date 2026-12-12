# Kemu

**Kemu es una aplicación de terminal para crear, ejecutar y administrar máquinas virtuales con QEMU.** Puedes instalar un sistema desde una ISO o importar un disco QCOW2. Las máquinas siguen en ejecución cuando cierras Kemu y puedes retomar el control al volver a abrirlo.

[![Estado de las pruebas de Kemu](https://github.com/Diego24Vas/kemu/actions/workflows/rust.yml/badge.svg?branch=main)](https://github.com/Diego24Vas/kemu/actions/workflows/rust.yml?query=branch%3Amain)
[![Licencia GPLv3](https://img.shields.io/badge/licencia-GPLv3-blue)](LICENSE)

[Funciones](#funciones) · [Instalación](#instalacion) · [Primer uso](#primer-uso) · [Referencia rápida](#referencia)

<a id="funciones"></a>

## 🧰 Funciones

| Área | Qué puedes hacer |
| --- | --- |
| Máquinas y hardware | Crear una VM desde una ISO, importar un QCOW2 y ajustar RAM, vCPU y red. Configurar UEFI, Secure Boot y TPM 2.0 según el host. |
| Control y monitorización | Encender, pausar, reanudar, reiniciar y apagar. Consultar CPU y RAM del host junto a las gráficas de recursos, tráfico y disco de la VM. |
| Red | Ver IPv4, IPv6 y MAC, consultar puertos TCP en escucha y configurar reenvíos NAT para TCP y UDP. |
| Discos y copias | Ampliar un disco, gestionar snapshots y clonar una VM. Exportar, verificar o restaurar copias en segundo plano mientras consultas el inventario. |
| Inventario y diagnóstico | Agrupar máquinas de varios volúmenes con alias, comprobar los requisitos de arranque y consultar los registros de QEMU y los últimos 64 eventos de cada VM. |

<a id="instalacion"></a>

## 📦 Instalación

Abre una terminal en la raíz del repositorio y elige tu sistema.

<details open>
<summary><strong>🐧 Linux · Fedora, Ubuntu, Debian y Arch Linux</strong></summary>

```sh
./install.sh
kemu
```

Para revisar los cambios antes de instalar, ejecuta `./install.sh --plan`. El script usa el gestor de paquetes de tu distribución para instalar QEMU con interfaz gráfica, utilidades de disco, OVMF, `swtpm` y `xorriso`. Prepara Rust si hace falta, verifica la descarga de la fuente con SHA-256 y compila Kemu para tu usuario. Usa `sudo` para instalar dependencias y configurar los permisos USB en Linux. [Ver instalador de Linux](install.sh)

</details>

<details>
<summary><strong>🪟 Windows · PowerShell</strong></summary>

```powershell
.\install.ps1
kemu
```

Para revisar el plan, ejecuta `.\install.ps1 -Plan`. El script usa WinGet para instalar QEMU, Rust y las herramientas de C++ de Visual Studio cuando faltan. Si tu equipo necesita WinGet, instala o actualiza **App Installer** desde Microsoft Store. [Ver instalador de Windows](install.ps1)

</details>

Después de instalar, ejecuta `kemu doctor` para comprobar QEMU y la aceleración disponible. Si la terminal aún no encuentra `kemu`, abre una nueva. En Linux también puedes usar la ruta que imprime el instalador.

<details>
<summary><strong>🔄 Actualizar Kemu</strong></summary>

Si hay una versión nueva, Kemu muestra un aviso en el encabezado del inventario. Ejecuta `kemu update` desde la terminal. En Linux y Windows x86-64, el comando comprueba que la versión publicada procede de `main`, descarga el ejecutable y verifica su SHA-256 antes de sustituirlo. Las máquinas y preferencias se conservan en sus carpetas habituales.

</details>

<a id="primer-uso"></a>

## 🚀 Primer uso

1. Abre el inventario con `kemu`. Pulsa <kbd>i</kbd> para instalar desde una ISO o <kbd>a</kbd> para importar un QCOW2.
2. Selecciona la VM con <kbd>↑</kbd> o <kbd>↓</kbd>. Pulsa <kbd>g</kbd> para encenderla y <kbd>Enter</kbd> para abrir sus detalles.
3. En los detalles, usa <kbd>1</kbd> para Recursos, <kbd>2</kbd> para Puertos, <kbd>3</kbd> para Snapshots o <kbd>l</kbd> para los registros de QEMU.

<a id="referencia"></a>

## 📖 Referencia rápida

<details>
<summary><strong>Ajuste de pantalla al tamaño de la ventana</strong></summary>

Al iniciar una VM con QEMU GTK, la imagen se ajusta automáticamente al arrastrar los bordes, maximizar o restaurar la ventana. Si quieres que el escritorio invitado también cambie su resolución, prueba **Editar → Video → VirtIO (2D)**. El escritorio y el controlador gráfico del invitado deben admitir el cambio dinámico. El perfil de video se aplica al próximo arranque.

</details>

<details>
<summary><strong>Audio experimental</strong></summary>

Las VMs Linux pueden configurar **Audio** al crearse, importarse o editarse. El ajuste se aplica al próximo arranque. **Silenciado** presenta una tarjeta virtual sin salida en el anfitrión. Los perfiles de reproducción requieren que QEMU incluya su backend de audio. En anfitriones Linux, **Intel HD Audio** e **Intel HD directo** usan PulseAudio, y **PipeWire** usa su backend nativo. En VMs Windows el campo **Audio** está deshabilitado.

</details>

<details>
<summary><strong>Unidades USB en caliente</strong></summary>

Con la VM encendida, abre sus detalles, pulsa <kbd>4</kbd> y selecciona la unidad. Usa <kbd>Tab</kbd> para elegir **Conectar**, **Desconectar** o **Actualizar**. Expulsa primero la unidad desde el sistema invitado. Cuando Kemu termine de retirarla, puedes volver a usarla en el anfitrión.

- **Linux.** QEMU necesita acceso de lectura y escritura al dispositivo USB del anfitrión. Si la unidad está montada en `/run/media` o `/media`, **Conectar** la desmonta con `udisksctl`. Para otros puntos de montaje, desmonta la unidad desde el anfitrión antes de conectarla.
- **Windows.** Inicia Kemu con permisos de administrador y pon el disco USB **Sin conexión** en Administración de discos. Después de retirarlo de la VM, puedes volver a ponerlo **En línea**. Este método requiere que Windows permita poner el disco sin conexión, una opción que puede faltar en unidades extraíbles.

El instalador de Linux configura automáticamente los permisos para unidades USB de almacenamiento en la sesión local activa. Si ya tienes Kemu instalado y aparece **Sin permiso**, ejecuta `./install.sh --usb-only` desde el repositorio. Ese modo prepara USB sin recompilar Kemu. Si una unidad que ya estaba conectada todavía aparece sin permiso, expúlsala del anfitrión, vuelve a insertarla y pulsa **Actualizar**.

Las VMs iniciadas con una versión anterior necesitan un nuevo arranque para tener el controlador USB.

</details>

<details>
<summary><strong>Red y reenvíos NAT</strong></summary>

Con la VM apagada, abre **Puertos**, pulsa <kbd>n</kbd> y guarda las reglas con <kbd>F2</kbd>. Los cambios se aplican al próximo arranque. Para consultar los puertos en escucha se necesita un host Unix y **QEMU Guest Agent** en el invitado. Cuando el agente proporciona esos datos, Kemu muestra también el proceso, el PID y el usuario.

</details>

<details>
<summary><strong>Snapshots, copias y recuperación</strong></summary>

Los snapshots de disco requieren una VM apagada con BIOS y TPM desactivado. Selecciona un snapshot con las flechas y recorre las acciones con <kbd>Tab</kbd>. Restaurar y eliminar requieren confirmación. Al restaurar, se descartan los cambios de disco posteriores al snapshot.

Para verificar una copia completa, pulsa <kbd>v</kbd> en el inventario. Cuando termine, pulsa <kbd>t</kbd> para consultar la integridad, la disponibilidad del volumen de destino y los requisitos de arranque. [Guía de snapshots y copias](docs/guia.md#snapshots-de-disco)

</details>

<details>
<summary><strong>Comandos de terminal</strong></summary>

| Tarea | Comando |
| --- | --- |
| Listar máquinas y consultar su estado | `kemu list` · `kemu status --json` |
| Ver o editar la configuración | `kemu show mi-vm` · `kemu edit mi-vm` |
| Diagnosticar el arranque | `kemu doctor mi-vm --json` |
| Pausar, reanudar o solicitar el apagado | `kemu pause mi-vm` · `kemu resume mi-vm` · `kemu shutdown mi-vm` |
| Consultar el historial o los registros | `kemu history mi-vm` · `kemu logs mi-vm` |
| Verificar una copia para un volumen | `kemu verify /ruta/copia /ruta/volumen` |
| Consultar todos los comandos | `kemu help` |

</details>

<details>
<summary><strong>Iconos y fuente de la terminal</strong></summary>

En Linux, selecciona en tu terminal la familia Nerd Font que indica el instalador. En Windows, instala **JetBrainsMono Nerd Font Mono** y selecciónala en **Windows Terminal → Configuración → Perfil → Apariencia → Tipo de letra**. Si usas SSH, configura la fuente en el equipo desde el que abres la terminal. [Descargar Nerd Fonts](https://www.nerdfonts.com/font-downloads)

</details>

[Guía técnica completa](docs/guia.md) · [Licencia GNU GPLv3](LICENSE)

# Kemu

Kemu es una interfaz de terminal para **crear, ejecutar y administrar máquinas virtuales con QEMU**. Está escrita en Rust y reúne en una sola pantalla el inventario de máquinas, los controles de encendido y los datos que necesitas para saber qué está ocurriendo en cada VM.

Puedes empezar con una ISO de instalación o importar un disco QCOW2 existente. Una vez iniciada la máquina, puedes cerrar Kemu y volver a abrirlo más tarde para retomar el control de la sesión.

## Qué puedes hacer con Kemu

| Función | Qué puedes hacer |
| --- | --- |
| Crear e importar máquinas | Instalar desde una ISO con opciones de firmware, Secure Boot y TPM 2.0 según el host, o importar un disco QCOW2. |
| Configurar una VM | Ajustar RAM, vCPU y red. El editor muestra los valores anteriores y los nuevos antes de guardar. |
| Controlar su ejecución | Iniciar, pausar, reanudar, reiniciar o solicitar el apagado al sistema invitado. |
| Monitorizar recursos | Consultar gráficas en vivo de CPU, RAM, tráfico de red y lectura y escritura de disco. |
| Inspeccionar la red | Consultar direcciones IP, puertos TCP en escucha, reenvíos NAT y cambios recientes en recuadros separados. |
| Editar reenvíos NAT | Agregar, editar y quitar reglas TCP y UDP desde la vista Puertos y revisar la lista antes de guardar. |
| Gestionar snapshots | Crear, restaurar y eliminar snapshots de disco con nombre desde su propia pestaña. El recuadro de Hardware muestra los más recientes con su fecha y hora local. |
| Copias y clones | Exportar, verificar, restaurar o clonar en segundo plano. Pulsa **v** para verificar una copia y **t** para consultar el resultado. |
| Organizar volúmenes | Registrar carpetas con alias y reunir sus VMs en el inventario. |
| Diagnóstico e historial | **o** comprueba los requisitos de arranque. En los detalles, **h** muestra los últimos 64 eventos. |
| Revisar registros | Ver los mensajes de QEMU y consultar el registro de la última sesión después de apagar una VM. |

La inspección de puertos requiere **QEMU Guest Agent** en el sistema invitado y un host Unix. Cuando el invitado proporciona esos datos, Kemu también muestra el proceso, el PID y el usuario asociados al puerto. [Guía técnica de Kemu](rust/README.md)

## Instalación

Necesitas Rust estable con Cargo, además de `qemu-system-x86_64` y `qemu-img` en el `PATH`. Kemu puede usar KVM en Linux y Windows Hypervisor Platform en Windows cuando están disponibles.

### Linux

**Ubuntu y Debian**

```sh
sudo apt update
sudo apt install build-essential ca-certificates curl fontconfig qemu-system-x86 qemu-system-gui qemu-utils
```

**Fedora**

```sh
sudo dnf install gcc ca-certificates curl fontconfig qemu-system-x86 qemu-ui-gtk qemu-img
```

**Arch Linux**

```sh
sudo pacman -Syu --needed base-devel ca-certificates curl fontconfig qemu-desktop
```

Si todavía necesitas Rust y Cargo, instala la versión estable con `rustup`. Después, abre una nueva terminal. [Instrucciones oficiales de Rust](https://www.rust-lang.org/tools/install)

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Desde la raíz del repositorio, ejecuta el instalador de Kemu.

```sh
./install.sh
kemu
```

Si tu shell no encuentra `kemu`, añade el directorio de binarios de Cargo al `PATH`. Normalmente es `~/.cargo/bin`.

### Windows

1. Instala Rust estable con `rustup-init.exe` y las herramientas de compilación de Visual Studio con el componente **Desarrollo de escritorio con C++**. [Instrucciones oficiales de Rust](https://www.rust-lang.org/tools/install)
2. Descarga e instala QEMU para Windows de 64 bits. Añade al `PATH` del usuario la carpeta que contiene `qemu-system-x86_64.exe` y `qemu-img.exe`. [Descargas de QEMU](https://www.qemu.org/download/#windows)
3. Abre una nueva ventana de PowerShell y ejecuta desde la raíz del repositorio.

```powershell
cargo install --path rust --locked
kemu
```

### Comprobar las dependencias

```sh
cargo --version
qemu-system-x86_64 --version
qemu-img --version
```

### UEFI y TPM 2.0 en Linux

Si vas a activar **UEFI o Secure Boot**, instala el firmware OVMF. Si vas a usar **TPM 2.0**, instala `swtpm`. Puedes instalar ambos a la vez con el comando de tu distribución.

| Distribución | Comando |
| --- | --- |
| Ubuntu y Debian | `sudo apt install ovmf swtpm` |
| Fedora | `sudo dnf install edk2-ovmf swtpm` |
| Arch Linux | `sudo pacman -S --needed edk2-ovmf swtpm` |

### Iconos en la terminal

En Linux, el instalador detecta o instala una **Nerd Font** monoespaciada e indica qué familia seleccionar en el perfil de tu terminal. En Windows, instala **JetBrainsMono Nerd Font Mono** y selecciónala en **Windows Terminal → Configuración → Perfil → Apariencia → Tipo de letra**. Si usas SSH, configura la fuente en el equipo desde el que abres la terminal. [Descarga de Nerd Fonts](https://www.nerdfonts.com/font-downloads)

## Primer uso

1. Ejecuta `kemu` para abrir el inventario. Pulsa **i** para instalar desde una ISO o **a** para importar un QCOW2.
2. Selecciona una máquina con **↑** y **↓**. Pulsa **g** para iniciarla o **Enter** para abrir sus detalles.
3. En los detalles, pulsa **1** para ver Recursos, **2** para entrar a Puertos, **3** para abrir Snapshots o **l** para ver los registros de QEMU.
4. Con la VM apagada, pulsa **n** en Puertos para editar las reglas NAT. Pulsa **F2** para guardarlas. Se aplicarán en el próximo arranque.

En **Snapshots**, usa ↑ y ↓ para seleccionar un snapshot. Recorre las acciones disponibles con ←, → o Tab y pulsa Enter para activar la acción resaltada. Restaurar y eliminar requieren confirmación. La gestión de snapshots de disco requiere una VM apagada con BIOS y TPM desactivado. Restaurar recupera el contenido del disco al momento del snapshot y descarta los cambios posteriores. [Guía de snapshots](rust/README.md#snapshots-de-disco)

También puedes usar la línea de comandos:

```sh
kemu list
kemu doctor
kemu doctor mi-vm --json
kemu verify /ruta/copia /ruta/volumen
kemu history mi-vm
kemu status --json
kemu pause mi-vm
kemu resume mi-vm
kemu shutdown mi-vm
kemu logs mi-vm
kemu show mi-vm
kemu edit mi-vm
kemu help
```

## Licencia

[GNU General Public License, versión 3](LICENSE)

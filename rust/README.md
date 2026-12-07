# Kemu en Rust

Desde este directorio, instala el binario con `cargo install --path . --locked`.
Instala QEMU para x86-64 y agrega al PATH su directorio de ejecutables
(en Windows, el que contiene qemu-system-x86_64.exe y qemu-img.exe).

Ejecuta `kemu` para abrir el menú o `kemu help` para consultar los subcomandos.
Usa `kemu list` para descubrir discos de Python y `kemu show nombre` para consultar
su JSON. Desde Ubicaciones puedes elegir el directorio de las nuevas VMs.
La importación con `kemu add` convierte el contenido visible del disco a un
QCOW2 independiente. El destino debe tener un nombre libre.

Si falla el arranque, comprueba que QEMU esté en PATH, que KVM esté disponible
y accesible en Linux o que Windows Hypervisor Platform esté habilitada en Windows.
Para comprobar la CLI ejecuta `cargo test --locked`.

Al ejecutar `kemu` se abre el inventario a pantalla completa. Navega con las
flechas o con j/k. g inicia la VM seleccionada y b permite elegir una ISO
para reanudar una instalación. Los formularios usan la terminal hasta
terminar la operación. Pulsa q para salir del inventario.

Desde el inventario, i y b abren el explorador de ISO y a abre el de QCOW2.
Usa Enter para entrar en una carpeta o elegir un archivo, ← para subir y Tab
para alternar entre ubicaciones. Pulsa / para filtrar los nombres de la carpeta
actual, escribe el texto y pulsa Enter para aplicar el filtro.

Al iniciar una VM desde la TUI, el inventario vuelve a estar disponible. En la VM
seleccionada, p alterna pausa y reanudación, s solicita apagado al invitado,
r reinicia el hardware virtual y x fuerza el apagado. F5 actualiza el inventario.
Reiniciar y forzar el apagado
piden confirmación. Las VMs iniciadas con Kemu siguen en ejecución al salir o
cerrar la terminal. Al volver a abrir Kemu, el inventario recupera su estado y
permite controlarlas.

Enter abre los detalles de la VM. Tab y las flechas horizontales recorren los botones.
Enter activa el botón seleccionado. L (minúscula) abre los logs de QEMU y Esc vuelve.
Las gráficas muestran CPU del proceso respecto a las vCPU asignadas, RAM
residente y tráfico total de su interfaz virtual.

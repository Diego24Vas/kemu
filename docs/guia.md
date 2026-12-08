# Guía técnica de Kemu

Desde la raíz del repositorio, instala el binario con `cargo install --path . --locked`.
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
Enter activa el botón seleccionado. **l** abre los logs de QEMU y Esc vuelve.
Las gráficas muestran CPU del proceso respecto a las vCPU asignadas, RAM
residente y tráfico total de su interfaz virtual. En la esquina superior derecha,
**Host** muestra el porcentaje de uso de la CPU y la RAM del equipo que ejecuta Kemu.
Las vistas interactivas actualizan estos indicadores cada segundo.

En los detalles, 1 abre Recursos y 2 abre Puertos. La IP y los puertos TCP
en escucha se consultan mediante QEMU Guest Agent. Kemu también puede
detectar la IP de una VM en los paquetes que envía su tarjeta de red. Para
consultar los puertos, instala y
activa el agente en el invitado. Windows necesita el controlador VirtIO Serial.
Para la lista de puertos, el agente debe permitir guest-exec y guest-exec-status.
Linux usa ss y Windows usa PowerShell. El canal se crea al arrancar la VM en
un host Unix. Si ya estaba encendida antes de actualizar Kemu, apágala e
iníciala de nuevo para agregar el canal.

Para máquinas nuevas, Kemu prepara QEMU Guest Agent al instalar desde una ISO
de Ubuntu Server 24.04 o posterior si `xorriso` está disponible en el host.
El instalador conserva sus preguntas y usa los repositorios de Ubuntu para
instalar el paquete al final. Si el agente no responde, **Puertos** muestra
los pasos para instalarlo dentro del invitado según el sistema seleccionado.

En Puertos, ↑ y ↓ seleccionan el puerto. RePág y AvPág recorren los detalles.
El agente consulta las escuchas TCP cada cinco segundos. Los últimos 32 cambios
se conservan durante la sesión de la VM y se muestran con hora UTC.

Para configurar reenvíos TCP y UDP, apaga la VM, abre sus detalles con Enter y pulsa
**2** para ir a Puertos. Pulsa **n** para abrir el editor NAT. Completa el
formulario, elige TCP o UDP con ← y → en **Protocolo** y pulsa Enter en **Agregar regla**. Por
ejemplo, `127.0.0.1:2222` como dirección del host y `22` como puerto invitado
permiten acceder al puerto TCP 22 desde el propio host.

Usa Tab para llegar a **Reglas agregadas**, ↑ y ↓ para seleccionar una regla,
Enter para editarla y Supr para quitarla. Pulsa **F2** para guardar el conjunto
de reglas y volver a Puertos. Esc cancela la edición del formulario o descarta
los cambios pendientes al salir del editor. QEMU aplica las reglas guardadas en
el próximo arranque de la VM.

## Snapshots de disco

Abre los detalles de una VM con Enter y pulsa **3**. Usa ↑ y ↓ para seleccionar un snapshot. Recorre las acciones disponibles con ←, → o Tab y pulsa Enter para activar la acción resaltada. Restaurar y eliminar requieren confirmación. El recuadro de Hardware muestra los snapshots más
recientes con su fecha y hora local, según la zona horaria del equipo. En la
pestaña puedes ver toda la lista.

Los snapshots guardan el disco QCOW2. La gestión requiere BIOS y TPM
desactivado. Al restaurar, se pierden los cambios del disco posteriores al
punto seleccionado.

## Copia completa de una VM apagada

En Recursos, selecciona **Exportar copia** y navega con las flechas hasta la carpeta de destino. Pulsa Enter para crear dentro la carpeta NOMBRE-copia. La copia incluye el QCOW2 independiente con sus snapshots internos, la configuración y el estado persistente de UEFI y TPM presente en la VM. Las ISO y el firmware del host se referencian por ruta.

Para recuperar la VM desde el inventario, pulsa **c** (Importar copia). Entra con **→** en la carpeta exportada y confirma con **Enter**. Kemu recupera la VM en el volumen actual. El nombre original debe estar libre. También puedes usar la CLI y elegir otro directorio de volúmenes.

```sh
kemu export mi-vm /ruta/copias/mi-vm
kemu restore /ruta/copias/mi-vm /ruta/volumen
```

Al omitir el último argumento se usa el volumen configurado. Si eliges otro volumen, Kemu lo registra en el inventario.

## Almacenamiento

En los detalles de la VM, selecciona **Almacenamiento** para consultar la capacidad virtual, la ocupación del QCOW2 y el espacio libre del host. Con la VM apagada, **Ampliar disco** permite indicar la nueva capacidad total en GiB. Después de confirmar, extiende la partición y el sistema de archivos desde el invitado para aprovechar el espacio.

## Clonar una VM

Con la VM apagada, abre sus detalles, selecciona **Clonar** e indica un nombre nuevo. El clon aparece en el volumen configurado con un disco QCOW2 independiente, sus snapshots, configuración y estado persistente de hardware. El nombre determina una MAC distinta. Los reenvíos NAT se muestran antes de clonar y se omiten en el clon para que la original conserve sus puertos. Puedes asignarle otros desde **Puertos**.

## Verificar y recuperar copias

Pulsa **v** en el inventario o ejecuta `kemu verify CARPETA [VOLUMEN]`. El informe muestra por separado la integridad del manifiesto, el disco y los archivos de hardware, la disponibilidad del destino y los requisitos de arranque del host. En el destino se comprueban colisiones de nombre, espacio disponible y creación de archivos y enlaces mediante una carpeta temporal. La comprobación de arranque consulta las dependencias y el medio de instalación sin encender la VM. Si alguna comprobación falla o queda pendiente, la CLI devuelve un código de salida distinto de cero.

Las exportaciones nuevas incluyen sumas SHA-256. En Linux se requiere `sha256sum` y en Windows se usa Windows PowerShell. La restauración comprueba el contenido preparado antes de publicar la VM. Las copias de versión 1 siguen siendo restaurables y la verificación indica que carecen de sumas de origen.

La TUI exporta, verifica, restaura o clona en segundo plano, con una operación de copia a la vez. Puedes navegar por el inventario y consultar otras VMs. El contador de MiB incluye las pasadas de copia y cálculo de sumas. Pulsa **t** para leer el último resultado. Espera a que termine la operación antes de cerrar Kemu.

## Volúmenes, diagnóstico e historial

En **u → Ubicaciones → Administrar volúmenes registrados** puedes registrar una carpeta con un alias, elegir el destino predeterminado o retirar un volumen del inventario. Las carpetas desconectadas conservan su registro. El inventario reúne las VMs de los volúmenes disponibles y muestra el alias del volumen si tiene uno configurado. Una restauración por CLI a otro volumen lo registra automáticamente. Usa la ruta absoluta del QCOW2 cuando dos máquinas tengan el mismo nombre.

Pulsa **o** desde el inventario o los detalles para consultar el diagnóstico de la VM seleccionada. La CLI admite `kemu doctor [VM] --json`. Desde los detalles, **h** muestra el historial. También puedes ejecutar `kemu history VM`. Kemu conserva los últimos 64 eventos por VM, con fecha UTC, entre sesiones. Una solicitud de apagado y el fin de la sesión aparecen como eventos distintos.

## Publicar actualizaciones

Kemu usa el esquema `MAYOR.MENOR.PARCHE`. A partir de `1.0.1`, aumenta el número según el cambio más importante de la publicación.

| Tipo de cambio | Siguiente versión desde `1.0.1` |
| --- | --- |
| Cambios incompatibles en comandos, configuración o formatos de datos | `2.0.0` |
| Funciones nuevas compatibles | `1.1.0` |
| Correcciones de errores compatibles | `1.0.2` |

Aumenta la versión de Kemu en `Cargo.toml` y actualiza `Cargo.lock`. Integra los cambios en `main` y ejecuta el flujo **Publicar Kemu** desde esa rama en GitHub Actions. El flujo prueba y compila los ejecutables para Linux y Windows x86-64, crea la etiqueta de versión y publica los archivos en GitHub Releases. Los usuarios reciben el aviso al abrir el inventario y pueden instalar la versión con `kemu update`.

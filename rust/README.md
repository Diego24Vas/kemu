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

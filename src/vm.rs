use super::*;
use inquire::Confirm;
use serde_json::{Value, json};
use std::process::Command;
use tempfile::NamedTempFile;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn run_disk_operation(cmd: &mut Command, title: &str, percentage: bool) -> Result<()> {
    let output = tui::run_with_progress(cmd, title, percentage)?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("qemu-img: {} {}", output.status, error.trim()).into());
    }
    Ok(())
}

pub(super) fn disk_info(path: &Path) -> Result<Value> {
    read_disk_info(path, false)
}

pub(super) fn read_disk_info(path: &Path, shared: bool) -> Result<Value> {
    let mut cmd = Command::new("qemu-img");
    cmd.args(["info", "--output=json"]);
    if shared {
        cmd.arg("--force-share");
    }
    let out = cmd.arg("--").arg(path).output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

const GIB: u64 = 1 << 30;

pub(super) fn storage_menu(path: &Path) -> Result<()> {
    loop {
        let running = runtime::disk_locked(path)?;
        let info = read_disk_info(path, running)?;
        let capacity = info["virtual-size"]
            .as_u64()
            .ok_or("Capacidad virtual desconocida")?;
        println!("Capacidad virtual: {:.2} GiB", capacity as f64 / GIB as f64);
        for (label, bytes) in [
            ("Ocupación en el host", info["actual-size"].as_u64()),
            ("Espacio libre en el host", host_free_space(path).ok()),
        ] {
            match bytes {
                Some(n) => println!("{label}: {:.2} GiB", n as f64 / GIB as f64),
                None => println!("{label}: no disponible"),
            }
        }
        let mut actions = vec!["Volver"];
        if !running && info["format"] == "qcow2" {
            actions.push("Ampliar disco");
        }
        if Select::new("Almacenamiento", actions)
            .without_filtering()
            .prompt_skippable()?
            != Some("Ampliar disco")
        {
            return Ok(());
        }
        let Some(size) = Text::new("Nueva capacidad total en GiB")
            .with_validator(move |input: &str| {
                Ok(if parse_growth(input, capacity).is_some() {
                    Validation::Valid
                } else {
                    Validation::Invalid("Indica un entero mayor que la capacidad actual.".into())
                })
            })
            .prompt_skippable()?
        else {
            continue;
        };
        let target = parse_growth(&size, capacity).ok_or("Capacidad inválida")?;
        if confirm_action(
            &format!("¿Ampliar a {} GiB?", target / GIB),
            "Ampliar disco",
        )? {
            grow_disk(path, target)?;
            println!(
                "Disco ampliado. Extiende la partición y el sistema de archivos dentro del invitado para utilizar el espacio adicional."
            );
        }
    }
}

fn parse_growth(input: &str, current: u64) -> Option<u64> {
    input
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(GIB)
        .filter(|n| *n > current && *n <= i64::MAX as u64)
}

fn grow_disk(path: &Path, target: u64) -> Result<()> {
    let _lock = runtime::lock_disk(path)?;
    let info = disk_info(path)?;
    if info["format"] != "qcow2" || !info["virtual-size"].as_u64().is_some_and(|n| target > n) {
        return Err("Solo se puede ampliar un QCOW2 a una capacidad mayor.".into());
    }
    run_disk_operation(
        Command::new("qemu-img")
            .args(["resize", "-f", "qcow2", "--"])
            .arg(path)
            .arg(target.to_string()),
        "Ampliando disco",
        false,
    )?;
    session::record_disk(path, &format!("Disco ampliado a {target} bytes"));
    Ok(())
}

#[cfg(unix)]
pub(super) fn host_free_space(path: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the structure on success. The path lives through the call.
    if unsafe { libc::statvfs(name.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(windows)]
pub(super) fn host_free_space(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Ruta inválida"))?;
    let wide: Vec<_> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

#[test]
#[ignore = "requiere qemu-img"]
fn grows_only_an_offline_disk() {
    let temp = tempfile::tempdir().unwrap();
    let disk = temp.path().join("prueba.qcow2");
    assert!(
        Command::new("qemu-img")
            .args(["create", "-q", "-f", "qcow2"])
            .arg(&disk)
            .arg("1M")
            .status()
            .unwrap()
            .success()
    );
    let lock = runtime::lock_disk(&disk).unwrap();
    assert!(grow_disk(&disk, GIB).is_err());
    drop(lock);
    grow_disk(&disk, GIB).unwrap();
    assert_eq!(disk_info(&disk).unwrap()["virtual-size"], GIB);
    assert!(grow_disk(&disk, GIB / 2).is_err());
    assert!(parse_growth("18446744073709551615", GIB).is_none());
    assert!(host_free_space(&disk).is_ok());
}

#[derive(Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Snapshot {
    pub id: String,
    pub name: String,
    pub date_sec: u32,
    date_nsec: u32,
    vm_state_size: u64,
}

pub(super) fn snapshots_from_info(info: &Value) -> Result<Vec<Snapshot>> {
    if info["format"] != "qcow2" {
        return Err("Los snapshots requieren un disco QCOW2.".into());
    }
    let mut snapshots: Vec<Snapshot> = info
        .get("snapshots")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?
        .unwrap_or_default();
    snapshots.sort_by_key(|snapshot| std::cmp::Reverse((snapshot.date_sec, snapshot.date_nsec)));
    Ok(snapshots)
}

pub(super) fn snapshot_export_size(path: &Path, id: &str) -> Option<u64> {
    let selector = format!("snapshot.id={}", id.replace(',', ",,"));
    let output = Command::new("qemu-img")
        .args([
            "measure",
            "-U",
            "--output=json",
            "-f",
            "qcow2",
            "-O",
            "qcow2",
            "-l",
        ])
        .arg(selector)
        .arg("--")
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let info: Value = serde_json::from_slice(&output.stdout).ok()?;
    info["required"].as_u64()
}

pub(super) enum SnapshotAction<'a> {
    Create(&'a str),
    Restore(&'a Snapshot),
    Delete(&'a Snapshot),
}

pub(super) fn change_snapshot(path: &Path, action: SnapshotAction<'_>) -> Result<()> {
    let _lock = runtime::lock_disk(path)?;
    let cfg = read_config(&path.with_extension("json"))?;
    let hardware = hardware_config(&cfg)?;
    if !hardware.supports_disk_snapshots() {
        return Err("Los snapshots de disco requieren BIOS y TPM desactivado.".into());
    }
    let current = snapshots_from_info(&disk_info(path)?)?;
    let (flag, target, title) = match action {
        SnapshotAction::Create(name) => {
            if name.is_empty()
                || name.bytes().all(|byte| byte.is_ascii_digit())
                || name.len() > 64
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            {
                return Err(
                    "Usa hasta 64 bytes de letras, números, espacios, guion o guion bajo. Evita nombres solo numéricos.".into(),
                );
            }
            if current.iter().any(|s| s.name == name || s.id == name) {
                return Err("Ya existe un snapshot con ese nombre o ID.".into());
            }
            ("-c", name, "Creando snapshot")
        }
        SnapshotAction::Restore(snapshot) | SnapshotAction::Delete(snapshot) => {
            if current
                .iter()
                .filter(|s| s.id == snapshot.name || s.name == snapshot.name)
                .count()
                != 1
                || !current.contains(snapshot)
            {
                return Err(
                    "El snapshot cambió o su nombre es ambiguo. Actualiza la lista.".into(),
                );
            }
            if matches!(action, SnapshotAction::Restore(_)) && snapshot.vm_state_size != 0 {
                return Err("Este snapshot incluye estado de ejecución y no admite restauración de solo disco.".into());
            }
            let (flag, title) = if matches!(action, SnapshotAction::Restore(_)) {
                ("-a", "Restaurando snapshot")
            } else {
                ("-d", "Eliminando snapshot")
            };
            (flag, snapshot.name.as_str(), title)
        }
    };
    run_disk_operation(
        Command::new("qemu-img")
            .args(["snapshot", "-f", "qcow2", flag, target, "--"])
            .arg(path),
        title,
        false,
    )?;
    session::record_disk(
        path,
        &format!(
            "Snapshot {} · {target}",
            match flag {
                "-a" => "restaurado",
                "-c" => "creado",
                _ => "eliminado",
            }
        ),
    );
    Ok(())
}

pub(super) fn hardware_config(cfg: &Value) -> Result<session::Hardware> {
    Ok(cfg
        .get("hardware")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?
        .unwrap_or_default())
}

#[derive(serde::Deserialize)]
struct DiskExtent {
    zero: bool,
}

fn disk_is_empty(path: &Path) -> Result<bool> {
    let output = Command::new("qemu-img")
        .args(["map", "-f", "qcow2", "--output=json", "--"])
        .arg(path)
        .output()
        .map_err(|error| format!("No se pudo comprobar el disco con qemu-img: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "No se pudo leer {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let extents: Vec<DiskExtent> = serde_json::from_slice(&output.stdout)?;
    Ok(extents.iter().all(|extent| extent.zero))
}

fn check_iso(image: &Path) -> Result<()> {
    use std::io::Read;
    if !image.is_file() || !has_extension(image, "iso") {
        return Err(format!("ISO inválida o inaccesible: {}", image.display()).into());
    }
    fs::File::open(image)
        .and_then(|mut file| file.read_exact(&mut [0]))
        .map_err(|error| format!("No se pudo leer la ISO {}: {error}", image.display()))?;
    Ok(())
}

pub(super) fn prepare_guest_agent(
    cmd: &mut Command,
    image: &Path,
) -> io::Result<Option<tempfile::TempDir>> {
    let mut inspect = Command::new("xorriso");
    let info = match inspect
        .args(["-indev"])
        .arg(image)
        .arg("-pvd_info")
        .output()
    {
        Ok(info) if info.status.success() => info,
        _ => return Ok(None),
    };
    let volume = String::from_utf8_lossy(&info.stdout);
    let supported = volume.lines().any(|line| {
        line.split_once(':')
            .filter(|(field, _)| field.trim() == "Volume Id")
            .and_then(|(_, id)| id.trim().strip_prefix("Ubuntu-Server "))
            .and_then(|version| version.split_whitespace().next())
            .and_then(|version| version.split_once('.'))
            .and_then(|(major, _)| major.parse::<u32>().ok())
            .is_some_and(|major| major >= 24)
    });
    if !supported {
        return Ok(None);
    }

    let seed = tempfile::tempdir()?;
    fs::write(
        seed.path().join("meta-data"),
        "instance-id: kemu-installer\n",
    )?;
    fs::write(
        seed.path().join("user-data"),
        "#cloud-config\nautoinstall:\n  version: 1\n  interactive-sections: ['*']\n  late-commands:\n    - curtin in-target -- apt-get -y install qemu-guest-agent || true\n",
    )?;
    let output = Command::new("xorriso")
        .args([
            "-as", "mkisofs", "-quiet", "-volid", "CIDATA", "-rock", "-joliet", "-output",
        ])
        .arg(seed.path().join("agent.iso"))
        .arg(seed.path().join("user-data"))
        .arg(seed.path().join("meta-data"))
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let file = seed.path().join("agent.iso");
    let file = file.to_string_lossy().replace(',', ",,");
    cmd.args([
        "-drive",
        &format!("file={file},format=raw,if=ide,index=3,media=cdrom,readonly=on"),
    ]);
    Ok(Some(seed))
}

pub(super) fn boot_iso(
    path: &Path,
    cfg: &Value,
    requested: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let image = if let Some(image) = requested {
        image.canonicalize()?
    } else if !disk_is_empty(path)? {
        return Ok(None);
    } else if let Some(saved) = cfg["installation_iso"].as_str() {
        PathBuf::from(saved)
    } else {
        return Err(format!("Disco vacío: {}. Usa Con ISO en la TUI o kemu start VM --iso RUTA para instalar el sistema.", path.display()).into());
    };
    check_iso(&image)?;
    Ok(Some(image))
}

pub(super) fn inventory(home: &Path, p: &Preferences) -> Result<Vec<PathBuf>> {
    let mut disks = BTreeSet::new();
    for dir in [
        home.join("kemu/linux"),
        home.join("kemu/windows"),
        p.volume_dir.clone(),
    ]
    .into_iter()
    .chain(p.volumes.keys().cloned())
    {
        if !dir.exists() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file() && has_extension(&path, "qcow2") {
                disks.insert(path.canonicalize()?);
            }
        }
    }
    Ok(disks.into_iter().collect())
}

fn save(path: &Path, cfg: &Value, new: bool) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().ok_or("Ruta inválida")?)?;
    serde_json::to_writer_pretty(tmp.as_file_mut(), cfg)?;
    tmp.as_file().sync_all()?;
    if new {
        tmp.persist_noclobber(path)?;
    } else {
        tmp.persist(path)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Protocol {
    #[default]
    Tcp,
    Udp,
}
impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct NatRule {
    #[serde(default)]
    pub protocol: Protocol,
    pub host: std::net::SocketAddrV4,
    pub guest_port: u16,
}

impl std::fmt::Display for NatRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} → invitado {} {}",
            self.host,
            self.protocol.as_str().to_uppercase(),
            self.guest_port
        )
    }
}

pub(super) fn nat_rules(cfg: &Value) -> Result<Vec<NatRule>> {
    Ok(cfg
        .get("reenvios_nat")
        .or_else(|| cfg.get("reenvios_tcp"))
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?
        .unwrap_or_default())
}

pub(super) fn uses_nat(cfg: &Value) -> bool {
    let net = cfg["tipo_conexion"].as_str().unwrap_or("NAT");
    !net.contains("Ninguna") && !net.contains("Bridge")
}

pub(super) fn network_mac(path: &Path, cfg: &Value) -> Result<Option<String>> {
    let net = cfg["tipo_conexion"].as_str().unwrap_or("NAT");
    if net.contains("Ninguna") {
        return Ok(None);
    }
    let name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or("Nombre inválido")?;
    Ok(Some(crate::mac::address(name)))
}

pub(super) fn read_config(meta: &Path) -> Result<Value> {
    let cfg: Value = serde_json::from_reader(
        fs::File::open(meta).map_err(|e| format!("{}: {e}", meta.display()))?,
    )?;
    if !cfg.is_object() {
        return Err("Configuración inválida".into());
    }
    Ok(cfg)
}

pub(super) fn save_config_edit(path: &Path, original: &Value, updated: &Value) -> Result<()> {
    let _lock = runtime::lock_disk(path)?;
    let meta = path.with_extension("json");
    if read_config(&meta)? != *original {
        return Err("La configuración cambió durante la edición. Abre el editor de nuevo.".into());
    }
    save(&meta, updated, false)?;
    session::record_disk(path, "Configuración actualizada");
    Ok(())
}

// Bare numbers from the Rust wizard represent GiB. Python required a suffix.
pub(super) fn normalize_ram(input: &str) -> Option<String> {
    let input = input.trim();
    let (digits, unit) = match input.as_bytes().last()?.to_ascii_uppercase() {
        unit @ (b'K' | b'M' | b'G' | b'T') => (&input[..input.len() - 1], unit as char),
        _ => (input, 'G'),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let amount = digits.parse::<u32>().ok().filter(|amount| *amount > 0)?;
    Some(format!("{amount}{unit}"))
}

pub(super) fn ram_mib(ram: &str) -> f64 {
    let (amount, unit) = ram.split_at(ram.len() - 1);
    let amount = f64::from(amount.parse::<u32>().expect("RAM normalizada"));
    match unit {
        "K" => amount / 1024.,
        "M" => amount,
        "G" => amount * 1024.,
        "T" => amount * 1024. * 1024.,
        _ => unreachable!("unidad de RAM normalizada"),
    }
}

pub(super) fn ram_display(ram: &str) -> String {
    match ram.as_bytes().last() {
        Some(b'K' | b'M' | b'G' | b'T') => {
            format!("{} {}iB", &ram[..ram.len() - 1], &ram[ram.len() - 1..])
        }
        _ => ram.to_owned(),
    }
}

fn accelerator_available(exe: &str, accel: &str) -> Result<bool> {
    let caps = Command::new(exe).args(["-accel", "help"]).output()?;
    Ok(String::from_utf8_lossy(&caps.stdout)
        .lines()
        .any(|l| l.trim() == accel)
        && (cfg!(windows)
            || fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/kvm")
                .is_ok()))
}

pub(super) fn tool_version(name: &str) -> Result<()> {
    let output = Command::new(name)
        .arg("--version")
        .output()
        .map_err(|e| format!("Comprueba la instalación y el PATH de {name}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{name} terminó con {}", output.status).into());
    }
    Ok(())
}

pub(super) fn diagnose(path: Option<&Path>) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut add = |name: &str, state: &str, detail: String| {
        rows.push(json!({"check":name,"state":state,"detail":detail}))
    };
    let result = (|| -> Result<()> {
        macro_rules! check {
            ($name:expr,$result:expr $(,)?) => {
                match $result as Result<()> {
                    Ok(()) => add($name, "OK", String::new()),
                    Err(e) => add($name, "ERROR", e.to_string()),
                }
            };
        }
        for tool in ["qemu-system-x86_64", "qemu-img"] {
            check!(tool, tool_version(tool));
        }
        let accel = if cfg!(windows) { "whpx" } else { "kvm" };
        match accelerator_available("qemu-system-x86_64", accel) {
            Ok(true) => add("Aceleración", "OK", accel.into()),
            Ok(false) => add(
                "Aceleración",
                "AVISO",
                format!("Revisa el acceso a {accel}. Kemu puede ofrecer emulación lenta."),
            ),
            Err(e) => check!("Aceleración", Err(e)),
        }
        if let Some(path) = path {
            let cfg = read_config(&path.with_extension("json"))?;
            let hw = hardware_config(&cfg)?;
            let running = runtime::disk_locked(path)?;
            check!(
                "Disco QCOW2",
                (|| {
                    fs::OpenOptions::new()
                        .read(true)
                        .write(!running)
                        .open(path)?;
                    if read_disk_info(path, running)?["format"] != "qcow2" {
                        return Err("Se requiere un disco QCOW2.".into());
                    }
                    Ok(())
                })(),
            );
            if !running {
                check!(
                    "Medio de arranque",
                    boot_iso(path, &cfg, None).and_then(|iso| {
                        if let Some(image) = iso {
                            fs::File::open(image)?;
                        }
                        Ok(())
                    }),
                );
            } else {
                add(
                    "Medio de arranque",
                    "AVISO",
                    "Apaga la VM para comprobar el medio.".into(),
                );
            }
            if hw.secure_boot && !hw.uefi {
                check!("Secure Boot", Err("Activa UEFI.".into()));
            }
            if hw.uefi {
                check!(
                    "Firmware UEFI",
                    hardware::check_firmware(
                        &runtime::disk_state_dir(path)?.join("hardware"),
                        hw.secure_boot,
                    )
                    .map_err(Into::into),
                );
            }
            if hw.tpm2 {
                check!("TPM 2.0 (swtpm)", tool_version("swtpm"));
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        add("Configuración", "ERROR", e.to_string());
    }
    rows
}

pub(super) fn doctor_output(path: Option<&Path>, json: bool) -> Result<()> {
    let rows = diagnose(path);
    if json {
        println!("{}", serde_json::to_string(&rows)?);
    } else {
        for row in &rows {
            println!(
                "[{}] {} {}",
                row["state"].as_str().unwrap(),
                row["check"].as_str().unwrap(),
                row["detail"].as_str().unwrap()
            );
        }
    }
    if rows.iter().any(|r| r["state"] == "ERROR") {
        return Err("El diagnóstico encontró errores.".into());
    }
    Ok(())
}

fn start(
    path: &Path,
    cfg: &mut Value,
    requested_iso: Option<&Path>,
    sessions: Option<&mut session::Sessions>,
) -> Result<()> {
    let lock = runtime::lock_disk(path)?;
    let iso = boot_iso(path, cfg, requested_iso)?;
    if let Some(image) = iso.as_deref().filter(|_| requested_iso.is_some()) {
        let saved = image.to_str().ok_or("Ruta de ISO no representable")?;
        if cfg["installation_iso"] != saved {
            cfg["installation_iso"] = json!(saved);
            save(&path.with_extension("json"), cfg, false)?;
        }
    }
    let ram = normalize_ram(cfg["ram"].as_str().unwrap_or("2G"))
        .ok_or("RAM inválida en la configuración. Corrígela con kemu edit.")?;
    let exe = "qemu-system-x86_64";
    let video = crate::video::Video::from_config(cfg)?;
    let clipboard = cfg["clipboard"] == true;
    video.check(exe, clipboard)?;
    if clipboard {
        session::check_clipboard(exe)?;
    }
    let accel = if cfg!(windows) { "whpx" } else { "kvm" };
    let available = accelerator_available(exe, accel)?;
    let selected = if available {
        accel
    } else if Confirm::new("Sin aceleración disponible. ¿Usar emulación lenta?")
        .with_default(false)
        .prompt()?
    {
        "tcg"
    } else {
        return Ok(());
    };
    let win = cfg["guest"] == "Windows"
        || (cfg["guest"].is_null()
            && path.parent().and_then(Path::file_name) == Some("windows".as_ref()));
    let hw = hardware_config(cfg)?;
    if hw.secure_boot && !hw.uefi {
        return Err("Secure Boot requiere UEFI".into());
    }
    let q35 = hw.uefi || hw.tpm2;
    let mut cmd = Command::new(exe);
    video.configure(&mut cmd, clipboard);
    if cfg["silent_audio"] == true {
        // Keep an audio endpoint available to the guest without playing sound on the host.
        cmd.args([
            "-audiodev",
            "none,id=kemu-silent-audio",
            "-device",
            "intel-hda",
            "-device",
            "hda-output,audiodev=kemu-silent-audio",
        ]);
    }
    if q35 {
        cmd.args([
            "-machine",
            if hw.secure_boot { "q35,smm=on" } else { "q35" },
        ]);
    }
    let cpu = match &cfg["cpu"] {
        Value::String(cpu) => cpu.trim().parse::<u32>().ok(),
        Value::Number(cpu) => cpu.as_u64().and_then(|cpu| u32::try_from(cpu).ok()),
        Value::Null => Some(2),
        _ => None,
    }
    .filter(|&cpu| cpu > 0)
    .ok_or("Cantidad de vCPU inválida. Corrígela con kemu edit.")?;
    cmd.args([
        "-accel",
        selected,
        "-m",
        &ram,
        "-smp",
        &format!("cores={cpu},sockets=1"),
        "-device",
        "usb-tablet",
        "-usb",
    ]);
    #[cfg(any(target_os = "linux", windows))]
    cmd.args([
        "-device",
        &format!("qemu-xhci,id={}", crate::usb::CONTROLLER),
    ]);
    if selected == "kvm" {
        cmd.args(["-cpu", "host"]);
    }
    let file = path
        .to_str()
        .ok_or("Ruta no representable en QEMU")?
        .replace(',', ",,");
    if win {
        if !q35 {
            cmd.args(["-device", "ich9-ahci,id=ahci"]);
        }
        cmd.args([
            "-drive",
            &format!("file={file},format=qcow2,if=none,id=disk"),
            "-device",
            if q35 {
                "ide-hd,drive=disk,bus=ide.0"
            } else {
                "ide-hd,drive=disk,bus=ahci.0"
            },
            "-rtc",
            "base=localtime",
        ]);
    } else {
        cmd.args(["-drive", &format!("file={file},format=qcow2,if=virtio")]);
    }
    let net = cfg["tipo_conexion"].as_str().unwrap_or("NAT");
    if let Some(mac) = network_mac(path, cfg)? {
        let backend = if net.contains("Bridge") {
            format!(
                "bridge,br={}",
                cfg["nombre_bridge"].as_str().unwrap_or("br0")
            )
        } else {
            let mut backend = String::from("user");
            for rule in nat_rules(cfg)? {
                if rule.host.port() == 0 || rule.guest_port == 0 {
                    return Err("El puerto de reenvío debe ser mayor que cero".into());
                }
                backend.push_str(&format!(
                    ",hostfwd={}:{}-:{}",
                    rule.protocol.as_str(),
                    rule.host,
                    rule.guest_port
                ));
            }
            backend
        };
        let model = cfg["modelo_adaptador"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if win { "e1000" } else { "virtio-net" });
        cmd.args([
            "-netdev",
            &format!("{backend},id=n"),
            "-device",
            &format!("{model},netdev=n,mac={mac}"),
        ]);
    } else {
        cmd.args(["-nic", "none"]);
    }
    cmd.args([
        "-boot",
        if iso.is_some() {
            "order=c,once=d,strict=on"
        } else {
            "order=c,strict=on"
        },
    ]);
    if let Some(image) = iso.as_deref() {
        cmd.arg("-cdrom").arg(image);
    }
    let key = path.canonicalize()?;
    let agent_install_iso = iso
        .as_deref()
        .filter(|_| !win && cfg["setup_guest_agent"] == true);
    let machine = tui::wait_with_progress("Iniciando la máquina virtual", || {
        session::Machine::launch(
            &cmd,
            win,
            hw,
            clipboard,
            &key,
            lock,
            iso.is_some(),
            agent_install_iso,
            ram,
            cpu,
        )
    })?;
    if let Some(sessions) = sessions {
        sessions.insert(key, machine);
    } else {
        println!("VM activa: {}", path.display());
    }
    Ok(())
}

pub(super) fn matches_vm(disk: &Path, name: &Path) -> bool {
    disk == name
        || disk.file_stem() == Some(name.as_os_str())
        || disk.file_name() == Some(name.as_os_str())
}

pub(super) fn status(
    home: &Path,
    prefs: &Preferences,
    name: Option<&Path>,
    json_output: bool,
) -> Result<()> {
    let disks: Vec<_> = inventory(home, prefs)?
        .into_iter()
        .filter(|disk| name.is_none_or(|n| matches_vm(disk, n)))
        .collect();
    if name.is_some() && disks.len() != 1 {
        return Err("Indica una VM existente y única por nombre o ruta.".into());
    }
    let mut rows = Vec::new();
    for disk in disks {
        let (state, label) = match session::Machine::connect(&disk) {
            Some(machine) if machine.paused() => ("paused", "Pausada"),
            Some(_) => ("running", "En ejecución"),
            None if runtime::disk_locked(&disk)? => ("unknown", "Disco ocupado"),
            None => ("stopped", "Apagada"),
        };
        if json_output {
            rows.push(json!({"path":disk,"state":state}));
        } else {
            println!("{}    {label}", disk.display());
        }
    }
    if json_output {
        println!("{}", serde_json::to_string(&rows)?);
    }
    Ok(())
}

pub(super) fn dispatch(
    cmd: &str,
    arg: Option<PathBuf>,
    iso: Option<&Path>,
    home: &Path,
    config: &Path,
    p: &mut Preferences,
    sessions: Option<&mut session::Sessions>,
) -> Result<()> {
    match cmd {
        "help" | "--help" | "-h" => {
            println!(
                "kemu install [ISO] | add [QCOW2] | start [VM] | export VM CARPETA | restore CARPETA [VOLUMEN] | update | verify CARPETA [VOLUMEN] | history VM | doctor [VM] [--json] | status [VM] [--json] | pause VM | resume VM | shutdown VM | logs VM | list | show [VM] | edit [VM] | delete [VM] | help"
            );
            println!("Reanudar una instalación: kemu start VM --iso RUTA");
            return Ok(());
        }
        "install" | "add" => return create(cmd, arg, home, config, p, sessions),
        "doctor" if arg.is_none() => return doctor_output(None, false),
        "history" | "pause" | "resume" | "shutdown" | "logs" if arg.is_none() => {
            return Err("Indica el nombre o la ruta de la VM.".into());
        }
        "history" | "pause" | "resume" | "shutdown" | "logs" => (),
        "doctor" | "list" | "show" | "start" | "edit" | "delete" => (),
        _ => return Err(format!("Comando desconocido: {cmd}").into()),
    }
    let disks = inventory(home, p)?;
    if cmd == "list" {
        for d in disks {
            println!("{}", d.display())
        }
        return Ok(());
    }
    let matches: Vec<_> = disks
        .into_iter()
        .filter(|d| arg.as_ref().is_none_or(|n| matches_vm(d, n)))
        .collect();
    let path = match matches.as_slice() {
        [] => return Err("No se encontró la VM".into()),
        [one] => one.clone(),
        _ if arg.is_some() || matches!(cmd, "pause" | "resume" | "shutdown" | "logs") => {
            return Err("Nombre ambiguo. Indica la ruta de la VM.".into());
        }
        _ => {
            let i = Select::new(
                "VM",
                matches.iter().map(|p| p.display().to_string()).collect(),
            )
            .raw_prompt()?
            .index;
            matches[i].clone()
        }
    };
    if cmd == "history" {
        for line in session::history(&runtime::disk_state_dir(&path)?)? {
            println!("{line}");
        }
        return Ok(());
    }
    if cmd == "logs" {
        let logs = match session::Machine::connect(&path) {
            Some(machine) => machine.logs(),
            None => match session::saved_logs(&path) {
                Ok(lines) => lines,
                Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e.into()),
            },
        };
        for line in logs {
            println!("{line}");
        }
        return Ok(());
    }
    if matches!(cmd, "pause" | "resume" | "shutdown") {
        let mut machine = session::Machine::connect(&path)
            .ok_or("La VM no tiene una sesión activa disponible.")?;
        machine.control(if cmd == "pause" { "stop" } else { cmd })?;
        println!(
            "{}",
            match cmd {
                "pause" => "VM pausada.",
                "resume" => "VM en ejecución.",
                _ => "Apagado solicitado al invitado.",
            }
        );
        return Ok(());
    }
    let meta = path.with_extension("json");
    if cmd == "doctor" {
        return doctor_output(Some(&path), false);
    }
    if cmd == "delete" {
        let _lock = runtime::lock_disk(&path)?;
        if sessions.is_none() {
            println!("{}", path.file_stem().unwrap_or_default().to_string_lossy());
        }
        println!("Se borrarán permanentemente el disco y la configuración de la VM.");
        if !confirm_action("¿Eliminar esta VM?", "Eliminar VM")? {
            return Ok(());
        }
        disk_info(&path)?;
        let directory = runtime::disk_state_dir(&path)?;
        let hardware = directory.join("hardware");
        tui::wait_with_progress("Eliminando la máquina virtual", || {
            fs::remove_file(path)?;
            for name in [
                "last-log.json",
                "state.json",
                "history.json",
                "history.lock",
            ] {
                match fs::remove_file(directory.join(name)) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
            if hardware.exists() {
                fs::remove_dir_all(hardware)?;
            }
            if directory.is_dir() && fs::read_dir(&directory)?.next().is_none() {
                fs::remove_dir(&directory)?;
            }
            if meta.exists() {
                fs::remove_file(meta)?;
            }
            Ok(())
        })?;
        return Ok(());
    }
    if cmd != "edit" {
        println!("{}", path.display());
    }
    let mut cfg = read_config(&meta)?;
    match cmd {
        "show" => println!("{}", serde_json::to_string_pretty(&cfg)?),
        "edit" => {
            if runtime::disk_locked(&path)? {
                return Err("Apaga la VM antes de editar su configuración.".into());
            }
            if let Some(updated) = tui::edit_form(&path, &cfg)? {
                save_config_edit(&path, &cfg, &updated)?;
            }
        }
        "start" => start(&path, &mut cfg, iso, sessions)?,
        _ => unreachable!(),
    }
    Ok(())
}

fn create(
    cmd: &str,
    arg: Option<PathBuf>,
    home: &Path,
    config: &Path,
    p: &mut Preferences,
    sessions: Option<&mut session::Sessions>,
) -> Result<()> {
    let add = cmd == "add";
    let kind = if add {
        ImageKind::Qcow2
    } else {
        ImageKind::Iso
    };
    let image = match arg {
        Some(p) => Some(p.canonicalize()?),
        None if !add && !Confirm::new("¿Usar ISO?").with_default(true).prompt()? => None,
        None => match choose_image(kind, home, p)? {
            None => return Ok(()),
            v => v,
        },
    };
    if let Some(src) = &image {
        if add {
            if !has_extension(src, kind.extension())
                || !src.is_file()
                || disk_info(src)?["format"] != "qcow2"
            {
                return Err("El archivo debe ser un disco QCOW2 válido".into());
            }
        } else {
            check_iso(src)?;
        }
    }
    let Some(form) = tui::creation_form(image.as_deref(), &p.volume_dir, add, sessions.is_some())?
    else {
        return Ok(());
    };
    let name = form.name;
    let mut cfg = form.config;
    if let Some(iso) = image.as_deref().filter(|_| !add) {
        cfg["installation_iso"] = json!(iso.to_str().ok_or("Ruta de ISO no representable")?);
    }
    let size = form.size;
    let dest = p.volume_dir.join(format!("{name}.qcow2"));
    let meta = dest.with_extension("json");
    create_directory(&p.volume_dir)?;
    let tmp = NamedTempFile::new_in(&p.volume_dir)?.into_temp_path();
    let mut tool = Command::new("qemu-img");
    if let Some(size) = size {
        tool.args(["create", "-f", "qcow2"])
            .arg(&tmp)
            .arg(format!("{size}G"));
    } else {
        tool.args(["convert", "-p", "-f", "qcow2", "-O", "qcow2"])
            .arg(image.as_ref().ok_or("Falta disco")?)
            .arg(&tmp);
    }
    if sessions.is_some() {
        tui::clear_creation_form()?;
    }
    let title = if add {
        "Importando disco QCOW2"
    } else {
        "Creando disco QCOW2"
    };
    run_disk_operation(&mut tool, title, add)?;
    disk_info(&tmp)?;
    tmp.persist_noclobber(&dest)?;
    if let Err(err) = save(&meta, &cfg, true) {
        fs::remove_file(&dest)?;
        return Err(err);
    }
    println!("VM creada: {}", dest.display());
    if let Some(src) = &image {
        p.remember(src, kind.extension());
        p.save(config)?;
    }
    if !add {
        if let Some(iso) = image.as_deref() {
            start(&dest, &mut cfg, Some(iso), sessions)?;
        } else {
            println!(
                "Disco preparado. Usa Con ISO en la TUI o kemu start {name} --iso RUTA para instalar el sistema."
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requiere xorriso"]
fn prepares_agent_media_only_for_supported_ubuntu_server_isos() {
    let directory = tempfile::tempdir().unwrap();
    let contents = directory.path().join("contents");
    fs::create_dir(&contents).unwrap();
    for (label, supported) in [
        ("Ubuntu-Server 24.04.3 LTS amd64", true),
        ("Ubuntu 24.04.3 LTS amd64", false),
        ("Ubuntu-Server 22.04.5 LTS amd64", false),
    ] {
        let image = directory.path().join("installer.iso");
        let output = Command::new("xorriso")
            .args(["-as", "mkisofs", "-volid", label, "-output"])
            .arg(&image)
            .arg(&contents)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let mut qemu = Command::new("qemu-system-x86_64");
        let seed = prepare_guest_agent(&mut qemu, &image).unwrap();
        assert_eq!(seed.is_some(), supported);
        if let Some(seed) = seed {
            let output = Command::new("xorriso")
                .args(["-indev"])
                .arg(seed.path().join("agent.iso"))
                .args(["-pvd_info", "-ls", "/"])
                .output()
                .unwrap();
            let listing = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success());
            assert!(listing.contains("CIDATA"));
            assert!(listing.contains("user-data") && listing.contains("meta-data"));
            assert!(qemu.get_args().any(|arg| arg == "-drive"));
        }
    }
}

#[test]
fn normalizes_ram_from_wizard_and_existing_config() {
    assert_eq!(normalize_ram("2").as_deref(), Some("2G"));
    assert_eq!(normalize_ram(" 512m ").as_deref(), Some("512M"));
    assert_eq!(normalize_ram("4G").as_deref(), Some("4G"));
    for invalid in ["", "0", "2GM", "+2", "∞"] {
        assert_eq!(normalize_ram(invalid), None);
    }
}

#[test]
#[ignore = "requiere qemu-img"]
fn reuses_saved_iso_until_disk_contains_data() {
    let directory = tempfile::tempdir().unwrap();
    let empty = directory.path().join("empty.qcow2");
    run_disk_operation(
        Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&empty)
            .arg("1M"),
        "Creando disco QCOW2",
        false,
    )
    .unwrap();
    assert!(
        boot_iso(&empty, &json!({}), None)
            .unwrap_err()
            .to_string()
            .starts_with("Disco vacío:")
    );
    let raw = directory.path().join("data.raw");
    fs::write(&raw, [1; 512]).unwrap();
    let occupied = directory.path().join("with-data.qcow2");
    run_disk_operation(
        Command::new("qemu-img")
            .args(["convert", "-f", "raw", "-O", "qcow2"])
            .arg(raw)
            .arg(&occupied),
        "Creando disco de prueba",
        false,
    )
    .unwrap();
    let iso = directory.path().join("installer.iso");
    fs::write(&iso, [1]).unwrap();
    let cfg = json!({"installation_iso": iso});
    assert_eq!(boot_iso(&empty, &cfg, None).unwrap(), Some(iso.clone()));
    assert_eq!(boot_iso(&occupied, &cfg, None).unwrap(), None);
    assert_eq!(
        boot_iso(&occupied, &cfg, Some(&iso)).unwrap(),
        Some(iso.canonicalize().unwrap())
    );
}

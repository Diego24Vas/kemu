use super::*;
use inquire::Confirm;
use serde_json::{Value, json};
use std::process::Command;
use tempfile::NamedTempFile;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn execute(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if !status.success() {
        return Err(format!("{:?}: {status}", cmd.get_program()).into());
    }
    Ok(())
}

fn disk_info(path: &Path) -> Result<Value> {
    let out = Command::new("qemu-img")
        .args(["info", "--output=json"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[derive(serde::Deserialize)]
struct DiskExtent {
    zero: bool,
}

fn check_disk_boot_source(path: &Path) -> Result<()> {
    let output = Command::new("qemu-img")
        .args(["map", "-f", "qcow2", "--output=json"])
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
    if extents.iter().all(|extent| extent.zero) {
        return Err(format!("Disco vacío: {}. Usa Con ISO en la TUI o kemu start VM --iso RUTA para instalar el sistema.", path.display()).into());
    }
    Ok(())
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

pub(super) fn inventory(home: &Path, p: &Preferences) -> Result<Vec<PathBuf>> {
    let mut disks = BTreeSet::new();
    for dir in [
        home.join("kemu/linux"),
        home.join("kemu/windows"),
        p.volume_dir.clone(),
    ] {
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

fn resources(cfg: &mut Value) -> Result<()> {
    let ram = Text::new("RAM (2 = 2 GiB, o escribe 512M)")
        .with_default(cfg["ram"].as_str().unwrap_or("2G"))
        .with_validator(|input: &str| {
            Ok(if normalize_ram(input).is_some() {
                Validation::Valid
            } else {
                Validation::Invalid("Ingresa una cantidad válida, por ejemplo 2G o 512M.".into())
            })
        })
        .prompt()?;
    cfg["ram"] = json!(normalize_ram(&ram).ok_or("RAM inválida")?);
    let cpu = cfg["cpu"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| cfg["cpu"].as_u64().and_then(|n| n.try_into().ok()))
        .unwrap_or(2);
    cfg["cpu"] = json!(ask_size("vCPU", cpu)?.to_string());
    let net = Select::new("Red", vec!["Conservar", "NAT", "Ninguna", "Bridge"]).prompt()?;
    if net != "Conservar" {
        cfg["tipo_conexion"] = json!(net);
    }
    if net == "Bridge" {
        cfg["nombre_bridge"] = json!(Text::new("Interfaz puente").prompt()?);
    }
    Ok(())
}

fn start(
    path: &Path,
    cfg: &Value,
    iso: Option<&Path>,
    sessions: Option<&mut runtime::Sessions>,
) -> Result<()> {
    let lock = runtime::lock_disk(path)?;
    if let Some(image) = iso {
        check_iso(image)?;
    } else {
        check_disk_boot_source(path)?;
    }
    let ram = normalize_ram(cfg["ram"].as_str().unwrap_or("2G"))
        .ok_or("RAM inválida en la configuración. Corrígela con kemu edit.")?;
    let exe = "qemu-system-x86_64";
    let accel = if cfg!(windows) { "whpx" } else { "kvm" };
    let caps = Command::new(exe).args(["-accel", "help"]).output()?;
    let available = String::from_utf8_lossy(&caps.stdout)
        .lines()
        .any(|l| l.trim() == accel)
        && (cfg!(windows)
            || fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/kvm")
                .is_ok());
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
    let mut cmd = Command::new(exe);
    let cpu = cfg["cpu"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| cfg["cpu"].as_u64().unwrap_or(2).to_string());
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
    if selected == "kvm" {
        cmd.args(["-cpu", "host"]);
    }
    let file = path
        .to_str()
        .ok_or("Ruta no representable en QEMU")?
        .replace(',', ",,");
    if win {
        cmd.args([
            "-device",
            "ich9-ahci,id=ahci",
            "-drive",
            &format!("file={file},format=qcow2,if=none,id=disk"),
            "-device",
            "ide-hd,drive=disk,bus=ahci.0",
            "-rtc",
            "base=localtime",
        ]);
    } else {
        cmd.args(["-drive", &format!("file={file},format=qcow2,if=virtio")]);
    }
    let net = cfg["tipo_conexion"].as_str().unwrap_or("NAT");
    if net.contains("Ninguna") {
        cmd.args(["-nic", "none"]);
    } else {
        let backend = if net.contains("Bridge") {
            format!(
                "bridge,br={}",
                cfg["nombre_bridge"].as_str().unwrap_or("br0")
            )
        } else {
            "user".into()
        };
        let model = cfg["modelo_adaptador"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if win { "e1000" } else { "virtio-net" });
        cmd.args([
            "-netdev",
            &format!("{backend},id=n"),
            "-device",
            &format!(
                "{model},netdev=n,mac={}",
                crate::mac::address(
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .ok_or("Nombre inválido")?
                )
            ),
        ]);
    }
    cmd.args([
        "-boot",
        if iso.is_some() {
            "order=c,once=d,strict=on"
        } else {
            "order=c,strict=on"
        },
    ]);
    if let Some(image) = iso {
        cmd.arg("-cdrom").arg(image);
    }
    if let Some(sessions) = sessions {
        let key = path.canonicalize()?;
        sessions.insert(
            key,
            runtime::Machine::launch(&mut cmd, lock, iso.is_some())?,
        );
        Ok(())
    } else {
        execute(&mut cmd)
    }
}

pub(super) fn dispatch(
    cmd: &str,
    arg: Option<PathBuf>,
    iso: Option<&Path>,
    home: &Path,
    config: &Path,
    p: &mut Preferences,
    sessions: Option<&mut runtime::Sessions>,
) -> Result<()> {
    match cmd {
        "help" | "--help" | "-h" => {
            println!(
                "kemu install [ISO] | add [QCOW2] | start [VM] | list | show [VM] | edit [VM] | delete [VM] | help"
            );
            println!("Reanudar una instalación: kemu start VM --iso RUTA");
            return Ok(());
        }
        "install" | "add" => return create(cmd, arg, home, config, p, sessions),
        "list" | "show" | "start" | "edit" | "delete" => (),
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
        .filter(|d| {
            arg.as_ref().is_none_or(|n| {
                d == n
                    || d.file_stem() == Some(n.as_os_str())
                    || d.file_name() == Some(n.as_os_str())
            })
        })
        .collect();
    let path = match matches.as_slice() {
        [] => return Err("No se encontró la VM".into()),
        [one] => one.clone(),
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
    let meta = path.with_extension("json");
    if cmd == "delete" {
        let _lock = runtime::lock_disk(&path)?;
        println!("Eliminar {} y {}", path.display(), meta.display());
        if Some(Text::new("Confirma el nombre exacto").prompt()?.as_str())
            == path.file_stem().and_then(|s| s.to_str())
        {
            disk_info(&path)?;
            fs::remove_file(path)?;
            if meta.exists() {
                fs::remove_file(meta)?;
            }
        }
        return Ok(());
    }
    println!("{}", path.display());
    let mut cfg: Value = serde_json::from_reader(
        fs::File::open(&meta).map_err(|e| format!("{}: {e}", meta.display()))?,
    )?;
    if !cfg.is_object() {
        return Err("Configuración inválida".into());
    }
    match cmd {
        "show" => println!("{}", serde_json::to_string_pretty(&cfg)?),
        "edit" => {
            println!("{cfg}");
            resources(&mut cfg)?;
            if Confirm::new("¿Guardar cambios?").prompt()? {
                save(&meta, &cfg, false)?;
            }
        }
        "start" => start(&path, &cfg, iso, sessions)?,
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
    sessions: Option<&mut runtime::Sessions>,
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
    let cfg = form.config;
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
    execute(&mut tool)?;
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
            start(&dest, &cfg, Some(iso), sessions)?;
        } else {
            println!(
                "Disco preparado. Usa Con ISO en la TUI o kemu start {name} --iso RUTA para instalar el sistema."
            );
        }
    }
    Ok(())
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
fn rejects_empty_qcow2_and_accepts_allocated_data() {
    let directory = tempfile::tempdir().unwrap();
    let empty = directory.path().join("empty.qcow2");
    execute(
        Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&empty)
            .arg("1M"),
    )
    .unwrap();
    assert!(
        check_disk_boot_source(&empty)
            .unwrap_err()
            .to_string()
            .starts_with("Disco vacío:")
    );
    let raw = directory.path().join("data.raw");
    fs::write(&raw, [1; 512]).unwrap();
    let occupied = directory.path().join("with-data.qcow2");
    execute(
        Command::new("qemu-img")
            .args(["convert", "-f", "raw", "-O", "qcow2"])
            .arg(raw)
            .arg(&occupied),
    )
    .unwrap();
    check_disk_boot_source(&occupied).unwrap();
}

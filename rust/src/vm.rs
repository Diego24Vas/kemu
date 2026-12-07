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

fn inventory(home: &Path, p: &Preferences) -> Result<Vec<PathBuf>> {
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
fn normalize_ram(input: &str) -> Option<String> {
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

fn start(path: &Path, cfg: &Value, iso: Option<&Path>) -> Result<()> {
    if let Some(image) = iso
        && (!image.is_file() || !has_extension(image, "iso"))
    {
        return Err(format!("ISO inválida o inaccesible: {}", image.display()).into());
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
    if let Some(image) = iso {
        cmd.arg("-cdrom")
            .arg(image)
            .args(["-boot", "order=c,once=d"]);
    }
    execute(&mut cmd)
}

pub(super) fn dispatch(
    cmd: &str,
    arg: Option<PathBuf>,
    iso: Option<&Path>,
    home: &Path,
    config: &Path,
    p: &mut Preferences,
) -> Result<()> {
    match cmd {
        "help" | "--help" | "-h" => {
            println!(
                "kemu install [ISO] | add [QCOW2] | start [VM] | list | show [VM] | edit [VM] | delete [VM] | help"
            );
            println!("Reanudar una instalación: kemu start VM --iso RUTA");
            return Ok(());
        }
        "install" | "add" => return create(cmd, arg, home, config, p),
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
    let _disk_guard = if matches!(cmd, "start" | "delete") {
        let dir = path.parent().ok_or("Directorio inválido")?;
        let locks = dir.join(".kemu-locks");
        create_directory(&locks)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(locks.join(path.file_name().ok_or("Disco inválido")?))?;
        lock.try_lock()
            .map_err(|e| format!("VM ocupada o bloqueo no disponible: {e}"))?;
        Some(lock)
    } else {
        None
    };
    if cmd == "delete" {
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
        "start" => start(&path, &cfg, iso)?,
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
        if !src.is_file() || !has_extension(src, kind.extension()) {
            return Err("Imagen inválida".into());
        }
        if add && disk_info(src)?["format"] != "qcow2" {
            return Err("Formato distinto de QCOW2".into());
        }
    }
    let name = Text::new("Nombre de VM").prompt()?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "-_".contains(c))
    {
        return Err("Usa letras, números, guion o guion bajo".into());
    }
    let dest = p.volume_dir.join(format!("{name}.qcow2"));
    let meta = dest.with_extension("json");
    if dest.exists() || meta.exists() {
        return Err("El destino ya existe. Elige otro nombre.".into());
    }
    let guest = Select::new("Sistema invitado", vec!["Linux", "Windows"]).prompt()?;
    let mut cfg = json!({"guest":guest,"tipo_conexion":"NAT","ram":"2G","cpu":"2"});
    resources(&mut cfg)?;
    let size = if add {
        None
    } else {
        Some(ask_size("Disco (GiB)", 20)?)
    };
    println!("{} {cfg}", dest.display());
    if !Confirm::new("¿Crear la VM?").prompt()? {
        return Ok(());
    }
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
        start(&dest, &cfg, image.as_deref())?;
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

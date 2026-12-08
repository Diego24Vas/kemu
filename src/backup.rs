use super::*;
use std::path::Component;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub type Counter = std::sync::Arc<std::sync::atomic::AtomicU64>;
thread_local! {static TRANSFER:std::cell::RefCell<Option<Counter>>=const {std::cell::RefCell::new(None)};}
pub fn track_transfer(counter: Counter) {
    TRANSFER.with(|c| *c.borrow_mut() = Some(counter));
}

fn copy_entry(source: &Path, target: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    if kind.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_entry(&entry.path(), &target.join(entry.file_name()))?;
        }
    } else if kind.is_file() {
        if let Some(counter) = TRANSFER.with(|c| c.borrow().clone()) {
            use std::io::{Read, Seek, SeekFrom, Write};
            let mut input = fs::File::open(source)?;
            let mut output = fs::File::create_new(target)?;
            let mut buffer = vec![0; 1024 * 1024];
            let mut length = 0;
            loop {
                let n = input.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                if buffer[..n].iter().all(|&b| b == 0) {
                    output.seek(SeekFrom::Current(n as i64))?;
                } else {
                    output.write_all(&buffer[..n])?;
                }
                length += n as u64;
                counter.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
            }
            output.set_len(length)?;
            fs::set_permissions(target, input.metadata()?.permissions())?;
        } else {
            fs::copy(source, target)?;
        }
    } else {
        return Err(io::Error::other(format!(
            "Archivo especial en la copia: {}",
            source.display()
        )));
    }
    Ok(())
}

fn validate_disk(disk: &Path) -> Result<()> {
    if !fs::symlink_metadata(disk)?.is_file() {
        return Err("El disco debe ser un archivo regular".into());
    }
    let info = vm::disk_info(disk)?;
    if info["format"] != "qcow2"
        || !info["backing-filename"].is_null()
        || !info["format-specific"]["data"]["data-file"].is_null()
    {
        return Err("La copia requiere un QCOW2 independiente.".into());
    }
    Ok(())
}

pub fn export(disk: &Path, destination: &Path) -> Result<()> {
    let _lock = runtime::lock_disk(disk)?;
    validate_disk(disk)?;
    let mut cfg = vm::read_config(&disk.with_extension("json"))?;
    if cfg["guest"].is_null() && disk.parent().and_then(Path::file_name) == Some("windows".as_ref())
    {
        cfg["guest"] = serde_json::json!("Windows");
    }
    let destination = std::path::absolute(destination)?;
    let parent = destination.parent().ok_or("Destino inválido")?;
    let hardware = runtime::disk_state_dir(disk)?.join("hardware");
    if destination.try_exists()? || parent.canonicalize()?.starts_with(&hardware) {
        return Err("Elige una carpeta nueva fuera del estado de hardware.".into());
    }
    let stage = tempfile::tempdir_in(parent)?;
    let root = stage.path();
    copy_entry(disk, &root.join("disk.qcow2"))?;
    if hardware.try_exists()? {
        copy_entry(&hardware, &root.join("hardware"))?;
    }
    let name = disk
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Nombre de disco inválido")?;
    let mut manifest = serde_json::json!({"files": fingerprints(root)?, "version":2,"name":name,"config":cfg,"hardware":hardware.try_exists()?});
    manifest["manifest_sha256"] = checksum(serde_json::to_vec(&manifest)?.as_slice())?.into();
    fs::write(
        root.join("backup.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    fs::create_dir(&destination)?;
    // Publish the manifest last so an incomplete bundle cannot be restored.
    let mut published = Vec::new();
    for entry in ["disk.qcow2", "hardware", "backup.json"] {
        if entry == "hardware" && manifest["hardware"] == false {
            continue;
        }
        let target = destination.join(entry);
        if let Err(error) = fs::rename(root.join(entry), &target) {
            for (name, path) in published.into_iter().rev() {
                fs::rename(path, root.join(name))?;
            }
            fs::remove_dir(&destination)?;
            return Err(error.into());
        }
        published.push((entry, target));
    }
    Ok(())
}

fn manifest(bundle: &Path) -> Result<serde_json::Value> {
    let mut manifest = vm::read_config(&bundle.join("backup.json"))?;
    if manifest["version"] == 2 || manifest.get("manifest_sha256").is_some() {
        let expected = manifest
            .as_object_mut()
            .unwrap()
            .remove("manifest_sha256")
            .ok_or("Falta la suma del manifiesto")?;
        if expected != checksum(serde_json::to_vec(&manifest)?.as_slice())? {
            return Err("Manifiesto alterado".into());
        }
    }
    let name = manifest["name"]
        .as_str()
        .ok_or("Falta el nombre del disco")?;
    let file = Path::new(name);
    if !matches!(manifest["version"].as_u64(), Some(1 | 2))
        || !manifest["config"].is_object()
        || !matches!(
            file.components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
        || file.file_name() != Some(name.as_ref())
        || !has_extension(file, "qcow2")
    {
        return Err("Formato de copia inválido.".into());
    }
    manifest["hardware"]
        .as_bool()
        .ok_or("Manifest de hardware inválido")?;
    let hardware = bundle.join("hardware");
    let present = match fs::symlink_metadata(&hardware) {
        Ok(meta) if meta.is_dir() => true,
        Ok(_) => return Err("Entrada de hardware inválida".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if present != manifest["hardware"].as_bool().unwrap() {
        return Err("Estado de hardware incoherente".into());
    }
    Ok(manifest)
}

pub fn restore(bundle: &Path, volume: &Path) -> Result<PathBuf> {
    let manifest = manifest(bundle)?;
    let file = Path::new(manifest["name"].as_str().unwrap());
    let origin = bundle.join("hardware");
    let hardware = manifest["hardware"].as_bool().unwrap();
    install_copy(
        &bundle.join("disk.qcow2"),
        hardware.then_some(origin.as_path()),
        &manifest["config"],
        volume,
        file,
        Some(&manifest),
    )
}

pub fn clone_vm(source: &Path, name: &str, volume: &Path) -> Result<PathBuf> {
    let name = name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err("Indica un nombre de VM válido, sin ruta.".into());
    }
    let original = source
        .file_stem()
        .and_then(|n| n.to_str())
        .ok_or("Nombre original inválido")?;
    if crate::mac::address(original) == crate::mac::address(name) {
        return Err("Elige un nombre que genere una MAC distinta de la original.".into());
    }
    let _source_lock = runtime::lock_disk(source)?;
    validate_disk(source)?;
    let mut config = vm::read_config(&source.with_extension("json"))?;
    if config["guest"].is_null() {
        config["guest"] = serde_json::json!(guest::configured(&config, source).name);
    }
    config.as_object_mut().unwrap().remove("reenvios_tcp");
    config.as_object_mut().unwrap().remove("reenvios_nat");
    let hardware = runtime::disk_state_dir(source)?.join("hardware");
    let has_hardware = hardware.try_exists()?;
    install_copy(
        source,
        has_hardware.then_some(hardware.as_path()),
        &config,
        volume,
        Path::new(&format!("{name}.qcow2")),
        None,
    )
}

fn install_copy(
    source: &Path,
    hardware: Option<&Path>,
    cfg: &serde_json::Value,
    volume: &Path,
    file: &Path,
    manifest: Option<&serde_json::Value>,
) -> Result<PathBuf> {
    fs::create_dir_all(volume)?;
    let disk = volume.canonicalize()?.join(file);
    let _lock = runtime::lock_disk(&disk)?;
    let config = disk.with_extension("json");
    let state = runtime::disk_state_dir(&disk)?;
    if disk.try_exists()? || config.try_exists()? || state.try_exists()? {
        return Err("Ya existe una VM o estado de sesión con ese nombre en el destino.".into());
    }
    let stage = tempfile::tempdir_in(volume)?;
    let image = stage.path().join("disk.qcow2");
    copy_entry(source, &image)?;
    validate_disk(&image)?;
    let meta = stage.path().join("config.json");
    fs::write(&meta, serde_json::to_vec_pretty(cfg)?)?;
    if let Some(origin) = hardware {
        if !fs::symlink_metadata(origin)?.is_dir() {
            return Err("Estado de hardware inválido".into());
        }
        copy_entry(origin, &stage.path().join("hardware"))?;
    }
    if let Some(manifest) = manifest {
        compare_files(stage.path(), manifest)?;
    }
    fs::hard_link(meta, &config)?;
    let mut created_state = false;
    let publish = (|| -> io::Result<()> {
        if hardware.is_some() {
            fs::create_dir(&state)?;
            created_state = true;
            fs::rename(stage.path().join("hardware"), state.join("hardware"))?;
        }
        fs::hard_link(image, &disk)
    })();
    if let Err(e) = publish {
        fs::remove_file(config)?;
        if created_state {
            fs::remove_dir_all(state)?;
        }
        return Err(e.into());
    }
    session::record_disk(
        &disk,
        if manifest.is_some() {
            "VM restaurada desde copia"
        } else {
            "VM creada por clonación"
        },
    );
    Ok(disk)
}

#[test]
#[ignore = "requiere qemu-img"]
fn clone_preserves_snapshots_and_isolates_disk_and_ports() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("original.qcow2");
    for args in [
        vec![
            "create",
            "-q",
            "-f",
            "qcow2",
            source.to_str().unwrap(),
            "8M",
        ],
        vec!["snapshot", "-c", "base", source.to_str().unwrap()],
    ] {
        assert!(
            std::process::Command::new("qemu-img")
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let config =
        serde_json::json!({"ram":"4G","reenvios_tcp":[{"host":"127.0.0.1:2222","guest_port":22}]});
    fs::write(source.with_extension("json"), config.to_string()).unwrap();
    let lock = runtime::lock_disk(&source).unwrap();
    assert!(clone_vm(&source, "lab", temp.path()).is_err());
    drop(lock);
    let clone = clone_vm(&source, "lab", temp.path()).unwrap();
    assert!(clone_vm(&source, "lab", temp.path()).is_err());
    assert!(clone_vm(&source, "../escape", temp.path()).is_err());
    let cloned = vm::read_config(&clone.with_extension("json")).unwrap();
    assert_eq!(cloned["ram"], "4G");
    assert!(vm::nat_rules(&cloned).unwrap().is_empty());
    assert_eq!(
        vm::read_config(&source.with_extension("json")).unwrap(),
        config
    );
    assert_eq!(
        vm::disk_info(&clone).unwrap()["snapshots"][0]["name"],
        "base"
    );
    assert!(
        std::process::Command::new("qemu-img")
            .args(["resize", "-q"])
            .arg(&clone)
            .arg("16M")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(vm::disk_info(&source).unwrap()["virtual-size"], 8 << 20);
}

type Files = std::collections::BTreeMap<String, (u64, String)>;

pub(crate) fn checksum(mut input: impl std::io::Read) -> Result<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    #[cfg(unix)]
    let mut command = Command::new("sha256sum");
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile","-NonInteractive","-Command","$ErrorActionPreference='Stop'; [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash([Console]::OpenStandardInput())).Replace('-','')"]);
        cmd
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut sink = child.stdin.take().unwrap();
    let mut buffer = vec![0; 1024 * 1024];
    let transfer = (|| -> io::Result<()> {
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            sink.write_all(&buffer[..n])?;
            TRANSFER.with(|c| {
                if let Some(counter) = c.borrow().as_ref() {
                    counter.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    })();
    drop(sink);
    let output = child.wait_with_output()?;
    transfer?;
    let text = String::from_utf8_lossy(&output.stdout);
    let hash = text.split_whitespace().next().unwrap_or("");
    if !output.status.success() || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("No se pudo calcular SHA-256".into());
    }
    Ok(hash.to_ascii_lowercase())
}

fn fingerprints(root: &Path) -> Result<Files> {
    fn visit(root: &Path, relative: &Path, files: &mut Files) -> Result<()> {
        let path = root.join(relative);
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                visit(root, &relative.join(entry?.file_name()), files)?;
            }
        } else if meta.is_file() {
            let key = relative
                .components()
                .map(|c| c.as_os_str().to_str().ok_or("Nombre no Unicode"))
                .collect::<std::result::Result<Vec<_>, _>>()?
                .join("/");
            files.insert(
                key,
                (
                    meta.len(),
                    checksum(fs::File::open(&path)?)
                        .map_err(|e| format!("{}: {e}", path.display()))?,
                ),
            );
        } else {
            return Err(format!("Archivo especial: {}", path.display()).into());
        }
        Ok(())
    }
    let mut files = Files::new();
    visit(root, Path::new("disk.qcow2"), &mut files)?;
    if root.join("hardware").try_exists()? {
        visit(root, Path::new("hardware"), &mut files)?;
    }
    Ok(files)
}

fn compare_files(root: &Path, manifest: &serde_json::Value) -> Result<()> {
    if manifest["version"] == 1 {
        return Ok(());
    }
    let expected: Files = serde_json::from_value(manifest["files"].clone())?;
    let actual = fingerprints(root)?;
    for key in expected.keys().chain(actual.keys()) {
        if expected.get(key) != actual.get(key) {
            return Err(format!("Contenido diferente o archivo ausente: {key}").into());
        }
    }
    Ok(())
}

pub struct Report(Vec<(&'static str, Result<String>)>);
impl Report {
    pub fn failed(&self) -> bool {
        self.0.iter().any(|(_, r)| r.is_err())
    }
    pub fn text(&self) -> String {
        self.0
            .iter()
            .map(|(name, result)| {
                format!(
                    "{name}: {}",
                    match result {
                        Ok(s) => s.clone(),
                        Err(e) => format!("Pendiente o fallida · {e}"),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub fn verify(bundle: &Path, volume: &Path) -> Report {
    let metadata = manifest(bundle);
    let read_manifest = || metadata.as_ref().map_err(|e| e.to_string());
    let disk = bundle.join("disk.qcow2");
    let integrity = (|| {
        let m = read_manifest()?;
        validate_disk(&disk)?;
        compare_files(bundle, m)?;
        if m["version"] == 1 {
            return Err("Copia antigua sin sumas de origen; estructura válida".into());
        }
        Ok("Contenido verificado con SHA-256".into())
    })();
    let destination = (|| {
        let m = read_manifest()?;
        let path = volume.join(m["name"].as_str().unwrap());
        for target in [
            path.clone(),
            path.with_extension("json"),
            runtime::disk_state_dir(&path)?,
        ] {
            if target.try_exists()? {
                return Err(format!("Destino ocupado: {}", target.display()).into());
            }
        }
        fn size(path: &Path) -> Result<u64> {
            let m = fs::symlink_metadata(path)?;
            if m.is_file() {
                return Ok(m.len());
            }
            if !m.is_dir() {
                return Err("Archivo especial en la copia".into());
            }
            let mut bytes = 0;
            for entry in fs::read_dir(path)? {
                bytes += size(&entry?.path())?;
            }
            Ok(bytes)
        }
        let mut needed = size(&disk)? + fs::metadata(bundle.join("backup.json"))?.len();
        if m["hardware"] == true {
            needed += size(&bundle.join("hardware"))?;
        }
        let absolute = std::path::absolute(volume)?;
        let existing = absolute
            .ancestors()
            .find(|dir| dir.exists())
            .ok_or("Destino inaccesible")?;
        let free = vm::host_free_space(existing)?;
        if free < needed {
            return Err(
                format!("Espacio insuficiente: {needed} bytes necesarios, {free} libres").into(),
            );
        }
        let probe = tempfile::tempdir_in(existing)?;
        fs::File::create(probe.path().join("test"))?;
        fs::hard_link(probe.path().join("test"), probe.path().join("link"))?;
        Ok(format!(
            "{} disponible · {free} bytes libres",
            volume.display()
        ))
    })();
    let startup = (|| {
        let m = read_manifest()?;
        validate_disk(&disk)?;
        let cfg = &m["config"];
        let hw = vm::hardware_config(cfg)?;
        let mut errors = Vec::new();
        let mut check = |name: &str, r: Result<()>| {
            if let Err(e) = r {
                errors.push(format!("{name}: {e}"));
            }
        };
        check("QEMU", vm::tool_version("qemu-system-x86_64"));
        if hw.secure_boot && !hw.uefi {
            check("Secure Boot", Err("Activa UEFI.".into()));
        }
        if hw.uefi {
            check(
                "Firmware",
                hardware::check_firmware(&bundle.join("hardware"), hw.secure_boot)
                    .map_err(Into::into),
            );
        }
        if hw.tpm2 {
            check("TPM", vm::tool_version("swtpm"));
        }
        check(
            "Medio de arranque",
            vm::boot_iso(&disk, cfg, None).map(|_| ()),
        );
        if errors.is_empty() {
            Ok("Requisitos comprobados sin iniciar la VM".into())
        } else {
            Err(errors.join(" · ").into())
        }
    })();
    Report(vec![
        ("Integridad", integrity),
        ("Volumen de destino", destination),
        ("Requisitos de arranque", startup),
    ])
}

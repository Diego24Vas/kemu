use super::*;
use std::path::Component;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn copy_entry(source: &Path, target: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    if kind.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_entry(&entry.path(), &target.join(entry.file_name()))?;
        }
    } else if kind.is_file() {
        fs::copy(source, target)?;
    } else {
        return Err(io::Error::other(format!(
            "Archivo especial en la copia: {}",
            source.display()
        )));
    }
    Ok(())
}

fn validate_disk(disk: &Path) -> Result<()> {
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
    let manifest =
        serde_json::json!({"version":1,"name":name,"config":cfg,"hardware":hardware.try_exists()?});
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

pub fn restore(bundle: &Path, volume: &Path) -> Result<PathBuf> {
    let manifest = vm::read_config(&bundle.join("backup.json"))?;
    let name = manifest["name"]
        .as_str()
        .ok_or("Falta el nombre del disco")?;
    let file = Path::new(name);
    if manifest["version"] != 1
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
    let hardware = manifest["hardware"]
        .as_bool()
        .ok_or("Manifest de hardware inválido")?;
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
    copy_entry(&bundle.join("disk.qcow2"), &image)?;
    validate_disk(&image)?;
    let meta = stage.path().join("config.json");
    fs::write(&meta, serde_json::to_vec_pretty(&manifest["config"])?)?;
    if hardware {
        let origin = bundle.join("hardware");
        if !fs::symlink_metadata(&origin)?.is_dir() {
            return Err("Estado de hardware inválido".into());
        }
        copy_entry(&origin, &stage.path().join("hardware"))?;
    }
    fs::hard_link(meta, &config)?;
    let mut created_state = false;
    let publish = (|| -> io::Result<()> {
        if hardware {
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
    Ok(disk)
}

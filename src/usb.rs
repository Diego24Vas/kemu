//! Discovery and host-side validation for USB storage assigned to a live VM.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(any(target_os = "linux", windows))]
use std::process::Command;
use std::{fs::File, io};

pub const CONTROLLER: &str = "kemuusb";
#[cfg(any(target_os = "linux", windows))]
const BUS: &str = "kemuusb.0";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Drive {
    pub key: String,
    pub name: String,
    pub size: u64,
    pub blocked: Option<String>,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    pub mounted: Vec<String>,
    #[cfg(target_os = "linux")]
    bus: u32,
    #[cfg(target_os = "linux")]
    address: u32,
    #[cfg(target_os = "linux")]
    port: String,
    #[cfg(windows)]
    number: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Attached {
    pub id: String,
    pub drive: Drive,
    pub removing: bool,
}

#[cfg(any(target_os = "linux", windows))]
fn output(command: &mut Command) -> io::Result<Value> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let result = command.output()?;
    if !result.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&result.stderr).trim().to_owned(),
        ));
    }
    Ok(serde_json::from_slice(&result.stdout)?)
}

#[cfg(target_os = "linux")]
pub fn scan() -> io::Result<Vec<Drive>> {
    use std::{fs, path::Path};
    fn host_usage(node: &Value, mounted: &mut Vec<String>) -> bool {
        let Some(name) = node["kname"].as_str() else {
            return true;
        };
        let holders = fs::read_dir(Path::new("/sys/class/block").join(name).join("holders"))
            .map_or(true, |mut entries| entries.next().is_some());
        let Some(paths) = node["mountpoints"].as_array() else {
            return true;
        };
        let paths: Vec<_> = paths.iter().filter_map(Value::as_str).collect();
        // Only auto-unmount normal desktop mounts. Keep swap, OS mounts and
        // devices backing LVM or RAID out of the handoff path.
        let protected = paths
            .iter()
            .any(|path| !path.starts_with("/run/media/") && !path.starts_with("/media/"));
        if !paths.is_empty() && !protected {
            mounted.push(name.to_owned());
        }
        holders
            || protected
            || node["children"]
                .as_array()
                .is_some_and(|children| children.iter().any(|child| host_usage(child, mounted)))
    }
    let list = output(Command::new("lsblk").args([
        "--json",
        "--bytes",
        "--tree",
        "--output",
        "KNAME,TYPE,TRAN,MODEL,SIZE,MOUNTPOINTS",
    ]))?;
    let disks = list["blockdevices"]
        .as_array()
        .ok_or_else(|| io::Error::other("Inventario USB inválido"))?;
    let mut drives = disks
        .iter()
        .filter_map(|disk| {
            if disk["type"] != "disk" || disk["tran"] != "usb" {
                return None;
            }
            let path =
                fs::canonicalize(Path::new("/sys/class/block").join(disk["kname"].as_str()?))
                    .ok()?;
            let usb = path
                .ancestors()
                .find(|dir| dir.join("idVendor").is_file())?;
            let bus = fs::read_to_string(usb.join("busnum"))
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let address = fs::read_to_string(usb.join("devnum"))
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let port = usb.file_name()?.to_str()?.to_owned();
            let mut mounted = Vec::new();
            let blocked = host_usage(disk, &mut mounted);
            Some(Drive {
                key: format!("{bus}-{address}-{port}"),
                name: disk["model"]
                    .as_str()
                    .unwrap_or("Unidad USB")
                    .trim()
                    .to_owned(),
                size: disk["size"].as_u64()?,
                blocked: blocked.then(|| "Unidad en uso por el anfitrión".into()),
                mounted,
                bus,
                address,
                port,
            })
        })
        .collect::<Vec<_>>();
    drives.sort_by(|a, b| a.key.cmp(&b.key));
    drives.dedup_by(|duplicate, first| {
        if duplicate.key != first.key {
            return false;
        }
        first.mounted.append(&mut duplicate.mounted);
        if first.blocked.is_none() {
            first.blocked = duplicate.blocked.take();
        }
        true
    });
    Ok(drives)
}

#[cfg(windows)]
pub fn scan() -> io::Result<Vec<Drive>> {
    let disks = output(Command::new("powershell.exe").args([
        "-NoProfile", "-NonInteractive", "-Command",
        "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); ConvertTo-Json -Compress -InputObject @(Get-Disk | Where-Object { $_.BusType -eq 'USB' -and !($_.IsBoot -or $_.IsSystem) } | Select-Object Number, Path, FriendlyName, Size, IsOffline, IsReadOnly)",
    ]))?;
    let disks = disks
        .as_array()
        .ok_or_else(|| io::Error::other("Inventario USB inválido"))?;
    Ok(disks
        .iter()
        .filter_map(|disk| {
            let number = u32::try_from(disk["Number"].as_u64()?).ok()?;
            Some(Drive {
                key: format!("{number}:{}", disk["Path"].as_str()?),
                name: disk["FriendlyName"]
                    .as_str()
                    .unwrap_or("Unidad USB")
                    .to_owned(),
                size: disk["Size"].as_u64()?,
                blocked: if disk["IsOffline"] != true {
                    Some("Pon el disco sin conexión en Administración de discos".into())
                } else if disk["IsReadOnly"] != false {
                    Some("El disco es de solo lectura".into())
                } else {
                    None
                },
                number,
            })
        })
        .collect())
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn scan() -> io::Result<Vec<Drive>> {
    Err(io::Error::other(
        "USB disponible en anfitriones Linux y Windows",
    ))
}

impl Drive {
    #[cfg(target_os = "linux")]
    pub fn unplugged(&self) -> bool {
        match std::fs::read_to_string(
            std::path::Path::new("/sys/bus/usb/devices")
                .join(&self.port)
                .join("devnum"),
        ) {
            Ok(value) => value.trim().parse::<u32>().ok() != Some(self.address),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    pub fn mounted_on_host(&self) -> bool {
        #[cfg(target_os = "linux")]
        return !self.mounted.is_empty();
        #[cfg(not(target_os = "linux"))]
        false
    }

    pub fn unmount(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        for name in &self.mounted {
            if self.unplugged() {
                return Err(io::Error::other("La unidad USB se desenchufó"));
            }
            let result = Command::new("udisksctl")
                .args(["unmount", "--no-user-interaction", "--block-device"])
                .arg(std::path::Path::new("/dev").join(name))
                .output()
                .map_err(|error| {
                    io::Error::other(format!("No se pudo abrir udisksctl: {error}"))
                })?;
            if !result.status.success() {
                let reason = String::from_utf8_lossy(&result.stderr);
                return Err(io::Error::other(format!(
                    "No se pudo desmontar {name}: {}",
                    reason.trim()
                )));
            }
        }
        Ok(())
    }

    pub fn check_access(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            let path = format!("/dev/bus/usb/{:03}/{:03}", self.bus, self.address);
            File::options()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(|error| {
                    let message = if error.kind() == io::ErrorKind::PermissionDenied {
                        format!("Sin permiso para {path}. Ejecuta ./install.sh --usb-only.")
                    } else {
                        format!("No se puede abrir {path}: {error}")
                    };
                    io::Error::new(error.kind(), message)
                })?;
        }
        Ok(())
    }

    pub fn reserve(&self) -> io::Result<File> {
        // The OS releases the lock if the supervisor exits unexpectedly.
        #[cfg(target_os = "linux")]
        let name = format!("kemu-usb-{}-{}", self.bus, self.address);
        #[cfg(windows)]
        let name = format!("kemu-usb-{}", self.number);
        #[cfg(not(any(target_os = "linux", windows)))]
        let name = "kemu-usb-unsupported";
        let mut options = File::options();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(std::env::temp_dir().join(name))?;
        file.try_lock()
            .map_err(|err| io::Error::other(format!("USB reservado por otra sesión: {err}")))?;
        Ok(file)
    }

    pub fn device(&self, id: &str) -> Value {
        #[cfg(target_os = "linux")]
        return json!({"driver":"usb-host","id":id,"bus":BUS,"hostbus":self.bus,"hostaddr":self.address});
        #[cfg(windows)]
        return json!({"driver":"usb-storage","id":id,"bus":BUS,"drive":id});
        #[cfg(not(any(target_os = "linux", windows)))]
        json!({"id":id})
    }

    pub fn backend(&self, _id: &str) -> Option<Value> {
        #[cfg(windows)]
        return Some(json!({
            "driver":"raw", "node-name":_id,
            "file":{"driver":"host_device", "filename":format!(r"\\.\PhysicalDrive{}",self.number)}
        }));
        #[cfg(not(windows))]
        None
    }
}

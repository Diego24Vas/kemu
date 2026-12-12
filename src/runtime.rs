use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
};

pub struct Qemu {
    child: Child,
    monitor: Receiver<io::Result<Value>>,
    usb: Vec<UsbAttachment>,
    next_usb: u64,
    log: File,
    _lock: File,
    pub paused: bool,
    pub booted_with_iso: bool,
    pub assigned_ram: String,
    pub assigned_vcpus: u32,
    pub metrics: crate::metrics::Metrics,
    events: std::collections::VecDeque<String>,
    output: tempfile::NamedTempFile,
}
struct UsbAttachment {
    state: crate::usb::Attached,
    _reservation: File,
    backend: bool,
    deleted: bool,
}

impl Drop for Qemu {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Qemu {
    pub fn launch(
        cmd: &mut Command,
        lock: File,
        booted_with_iso: bool,
        assigned_ram: String,
        assigned_vcpus: u32,
    ) -> io::Result<Self> {
        let metrics = crate::metrics::Metrics::new(cmd)?;
        let output = tempfile::NamedTempFile::new()?;
        let log = output.reopen()?;
        let mut child = cmd
            .args(["-qmp", "stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log.try_clone()?)
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let (sender, monitor) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let message = line.and_then(|line| Ok(serde_json::from_str(&line)?));
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut machine = Self {
            child,
            monitor,
            usb: Vec::new(),
            next_usb: 0,
            log,
            _lock: lock,
            paused: false,
            booted_with_iso,
            assigned_ram,
            assigned_vcpus,
            metrics,
            output,
            events: Default::default(),
        };
        let handshake = (|| {
            if machine.message()?.get("QMP").is_none() {
                return Err(io::Error::other("Respuesta QMP inesperada"));
            }
            machine.command("qmp_capabilities")
        })();
        if let Err(e) = handshake {
            let _ = machine.child.kill();
            let _ = machine.child.wait();
            machine.log.rewind()?;
            let mut details = Vec::new();
            (&mut machine.log).take(8192).read_to_end(&mut details)?;
            let details = String::from_utf8_lossy(&details);
            return Err(io::Error::other(format!("{e}\n{}", details.trim())));
        }
        machine.record(if booted_with_iso {
            "QEMU iniciado desde ISO"
        } else {
            "QEMU iniciado desde disco"
        });
        Ok(machine)
    }
    fn message(&self) -> io::Result<Value> {
        self.monitor
            .recv()
            .map_err(|_| io::Error::other("QEMU cerró el monitor"))?
    }

    fn event(&mut self, msg: &Value) {
        if let Some(event) = msg["event"].as_str() {
            self.record(event);
            if event == "DEVICE_DELETED"
                && let Some(device) = msg["data"]["device"].as_str()
                && let Some(usb) = self.usb.iter_mut().find(|usb| usb.state.id == device)
            {
                usb.deleted = true;
                usb.state.removing = true;
            }
        }
    }

    fn command(&mut self, name: &str) -> io::Result<()> {
        self.command_with(name, json!({})).map(drop)
    }

    fn command_with(&mut self, name: &str, arguments: Value) -> io::Result<Value> {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"execute":name, "arguments":arguments}))?;
        input.flush()?;
        loop {
            let msg = self.message()?;
            self.event(&msg);
            if let Some(err) = msg.get("error") {
                return Err(io::Error::other(
                    err["desc"].as_str().unwrap_or("Error QMP").to_owned(),
                ));
            }
            if let Some(result) = msg.get("return") {
                self.record(name);
                return Ok(result.clone());
            }
        }
    }

    pub fn usb_devices(&self) -> Vec<crate::usb::Attached> {
        self.usb.iter().map(|usb| usb.state.clone()).collect()
    }

    pub fn attach_usb(&mut self, key: &str, allow_unmount: bool) -> io::Result<()> {
        let drive = crate::usb::scan()?
            .into_iter()
            .find(|drive| drive.key == key)
            .ok_or_else(|| io::Error::other("La unidad USB ya no está disponible"))?;
        if let Some(reason) = &drive.blocked {
            return Err(io::Error::other(reason.clone()));
        }
        let reservation = drive.reserve()?;
        let drive = crate::usb::scan()?
            .into_iter()
            .find(|drive| drive.key == key)
            .ok_or_else(|| io::Error::other("La unidad USB cambió antes de conectarse"))?;
        if let Some(reason) = &drive.blocked {
            return Err(io::Error::other(reason.clone()));
        }
        drive.check_access()?;
        if drive.mounted_on_host() {
            if !allow_unmount {
                return Err(io::Error::other(
                    "La unidad se montó en el anfitrión. Actualiza la lista y vuelve a conectar.",
                ));
            }
            drive.unmount()?;
            let current = crate::usb::scan()?
                .into_iter()
                .find(|current| current.key == key)
                .ok_or_else(|| io::Error::other("La unidad USB cambió al desmontarla"))?;
            if current.blocked.is_some() || current.mounted_on_host() {
                return Err(io::Error::other(
                    "La unidad USB sigue en uso por el anfitrión",
                ));
            }
        }
        self.next_usb += 1;
        let id = format!("kemu-drive-{}", self.next_usb);
        let backend = drive.backend(&id);
        if let Some(args) = &backend {
            self.command_with("blockdev-add", args.clone())?;
        }
        let result = self.command_with("device_add", drive.device(&id));
        #[cfg(target_os = "linux")]
        let added = result.is_ok();

        if result.is_ok() || backend.is_some() {
            self.usb.push(UsbAttachment {
                state: crate::usb::Attached {
                    id: id.clone(),
                    drive,
                    removing: result.is_err(),
                },
                _reservation: reservation,
                backend: backend.is_some(),
                deleted: result.is_err(),
            });
            self.poll_usb();
        }
        #[cfg(target_os = "linux")]
        if added {
            let attached = self.command_with(
                "qom-get",
                json!({
                    "path": format!("/machine/peripheral/{id}"), "property": "attached"
                }),
            );
            if !matches!(attached, Ok(Value::Bool(true))) {
                self.detach_usb(&id)?;
                return Err(io::Error::other(
                    "QEMU no pudo tomar control de la unidad USB",
                ));
            }
        }
        result.map(drop)
    }

    pub fn detach_usb(&mut self, id: &str) -> io::Result<()> {
        self.request_usb_removal(id)?;
        self.poll_usb();
        Ok(())
    }

    fn request_usb_removal(&mut self, id: &str) -> io::Result<()> {
        let index = self
            .usb
            .iter()
            .position(|usb| usb.state.id == id)
            .ok_or_else(|| io::Error::other("La unidad USB ya se retiró"))?;
        if !self.usb[index].state.removing {
            self.command_with("device_del", json!({"id":id}))?;
            self.usb[index].state.removing = true;
        }
        Ok(())
    }

    pub fn poll_usb(&mut self) -> bool {
        let mut changed = false;
        while let Ok(message) = self.monitor.try_recv() {
            if let Ok(message) = message {
                changed |= message["event"] == "DEVICE_DELETED";
                self.event(&message);
            }
        }
        #[cfg(target_os = "linux")]
        {
            let removed: Vec<_> = self
                .usb
                .iter()
                .filter(|usb| !usb.state.removing && usb.state.drive.unplugged())
                .map(|usb| usb.state.id.clone())
                .collect();
            for id in removed {
                match self.request_usb_removal(&id) {
                    Ok(()) => changed = true,
                    Err(error) => self.record(&format!(
                        "No se pudo retirar la unidad desenchufada: {error}"
                    )),
                }
            }
        }
        for index in (0..self.usb.len()).rev() {
            let usb = &self.usb[index];
            if !usb.deleted {
                continue;
            }
            if usb.backend {
                let args = json!({"node-name":usb.state.id});
                if let Err(error) = self.command_with("blockdev-del", args) {
                    self.record(&format!("No se pudo liberar el disco USB: {error}"));
                    continue;
                }
            }
            self.usb.remove(index);
            changed = true;
        }
        changed
    }

    pub fn control(&mut self, action: &str) -> io::Result<()> {
        match action {
            "stop" if self.paused => Ok(()),
            "resume" if !self.paused => Ok(()),
            "stop" | "resume" | "pause" => {
                self.command(if self.paused { "cont" } else { "stop" })?;
                self.paused = !self.paused;
                Ok(())
            }
            "quit" => self.command("quit"),
            "reset" => self.command("system_reset"),
            "shutdown" => {
                if self.paused {
                    self.command("cont")?;
                    self.paused = false;
                }
                self.command("system_powerdown")
            }
            _ => Err(io::Error::other("Acción desconocida")),
        }
    }
    pub(super) fn record(&mut self, text: &str) {
        if self.events.len() == 64 {
            self.events.pop_front();
        }
        self.events.push_back(text.to_owned());
    }
    pub fn sample(&mut self) {
        self.metrics.sample(self.child.id())
    }
    pub fn logs(&self) -> Vec<String> {
        let mut lines = self.events.iter().cloned().collect::<Vec<_>>();
        if let Ok(mut f) = self.output.reopen() {
            let offset = f
                .metadata()
                .map(|m| m.len().saturating_sub(8192))
                .unwrap_or(0);
            if f.seek(io::SeekFrom::Start(offset)).is_ok() {
                let mut bytes = Vec::new();
                if f.take(8192).read_to_end(&mut bytes).is_ok() {
                    lines.extend(String::from_utf8_lossy(&bytes).lines().map(str::to_owned));
                }
            }
        }
        lines
    }
    pub fn finished(&mut self) -> bool {
        if let Ok(Some(status)) = self.child.try_wait() {
            self.record(&format!("QEMU finalizó ({status})"));
            return true;
        }
        false
    }
}

pub fn disk_state_dir(path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Directorio inválido"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("Disco inválido"))?;
    let mut state_name = name.to_os_string();
    state_name.push(".session");
    Ok(parent.join(".kemu-locks").join(state_name))
}

fn open_disk_lock(path: &Path) -> io::Result<File> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Directorio inválido"))?
        .join(".kemu-locks");
    std::fs::create_dir_all(&dir)?;
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(
            dir.join(
                path.file_name()
                    .ok_or_else(|| io::Error::other("Disco inválido"))?,
            ),
        )
}

pub fn lock_disk(path: &Path) -> io::Result<File> {
    let file = open_disk_lock(path)?;
    file.try_lock()
        .map_err(|e| io::Error::other(format!("VM ocupada: {e}")))?;
    Ok(file)
}

pub fn disk_locked(path: &Path) -> io::Result<bool> {
    match open_disk_lock(path)?.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[test]
#[ignore = "requiere qemu-system-x86_64"]
fn controls_headless_qemu() {
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.args(["-accel", "tcg", "-display", "none", "-nodefaults"]);
    let mut machine = Qemu::launch(
        &mut cmd,
        tempfile::tempfile().unwrap(),
        false,
        "128M".into(),
        1,
    )
    .unwrap();
    let mut network_cmd = Command::new("qemu-system-x86_64");
    network_cmd.args([
        "-accel",
        "tcg",
        "-display",
        "none",
        "-nodefaults",
        "-netdev",
        "user,id=n",
        "-device",
        "e1000,netdev=n",
    ]);
    let mut other = Qemu::launch(
        &mut network_cmd,
        tempfile::tempfile().unwrap(),
        false,
        "128M".into(),
        1,
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    other.sample();
    assert_eq!(other.metrics.charts(1, 128.).len(), 5);
    for action in [
        "stop", "stop", "resume", "resume", "pause", "pause", "reset", "shutdown", "quit",
    ] {
        machine.control(action).unwrap();
    }
    assert!(machine.child.wait().unwrap().success());
    assert!(!other.finished());
    other.control("quit").unwrap();
    assert!(other.child.wait().unwrap().success());
}

#[test]
#[ignore = "requiere qemu-system-x86_64"]
fn hotplugs_usb_storage_headless() {
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.args([
        "-accel",
        "tcg",
        "-display",
        "none",
        "-nodefaults",
        "-device",
        "qemu-xhci,id=kemuusb",
    ]);
    let mut qemu = Qemu::launch(
        &mut cmd,
        tempfile::tempfile().unwrap(),
        false,
        "128M".into(),
        1,
    )
    .unwrap();
    let disk = tempfile::NamedTempFile::new().unwrap();
    disk.as_file().set_len(1024 * 1024).unwrap();
    let backend = json!({
        "driver":"raw", "node-name":"test-disk",
        "file":{"driver":"file", "filename":disk.path()}
    });
    qemu.command_with("blockdev-add", backend.clone()).unwrap();
    qemu.command_with(
        "device_add",
        json!({
            "driver":"usb-storage", "id":"test-usb", "bus":"kemuusb.0", "drive":"test-disk"
        }),
    )
    .unwrap();
    qemu.command_with("device_del", json!({"id":"test-usb"}))
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !qemu.logs().iter().any(|line| line == "DEVICE_DELETED") {
        assert!(
            std::time::Instant::now() < deadline,
            "QEMU no confirmó la retirada"
        );
        qemu.poll_usb();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    qemu.command_with("blockdev-del", json!({"node-name":"test-disk"}))
        .unwrap();
    qemu.command_with("blockdev-add", backend).unwrap();
    qemu.control("quit").unwrap();
    assert!(qemu.child.wait().unwrap().success());
}

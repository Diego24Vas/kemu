use crate::{metrics::Chart, runtime, video::Video, vm};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Serialize, Deserialize, Clone, Copy)]
#[serde(default)]
pub struct Hardware {
    pub uefi: bool,
    pub secure_boot: bool,
    pub tpm2: bool,
}

impl Hardware {
    pub(crate) fn supports_disk_snapshots(&self) -> bool {
        !self.uefi && !self.secure_boot && !self.tpm2
    }
}

pub type Sessions = BTreeMap<PathBuf, Machine>;

#[derive(Serialize, Deserialize)]
struct Launch {
    windows_guest: bool,
    hardware: Hardware,
    #[serde(default)]
    clipboard: bool,
    program: OsString,
    args: Vec<OsString>,
    booted_with_iso: bool,
    #[serde(default)]
    agent_install_iso: Option<PathBuf>,
    ram: String,
    vcpus: u32,
}

pub(crate) fn check_clipboard(program: &str) -> io::Result<()> {
    let displays = Command::new(program).args(["-display", "help"]).output()?;
    let channels = Command::new(program)
        .args(["-display", Video::GTK_CLIPBOARD, "-chardev", "help"])
        .output()?;
    let supports = |output: &std::process::Output, name: &str| {
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.trim() == name)
    };
    if !supports(&displays, "gtk") || !supports(&channels, "qemu-vdagent") {
        return Err(io::Error::other(
            "El portapapeles bidireccional requiere QEMU 11.1 o posterior con GTK y qemu-vdagent.",
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    id: OsString,
    paused: bool,
    booted_with_iso: bool,
    #[serde(default)]
    network: crate::network::Network,
    #[serde(default)]
    usb: Option<Vec<crate::usb::Attached>>,
    charts: Vec<Chart>,
    logs: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Control {
    id: OsString,
    action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usb: Option<UsbControl>,
}

#[derive(Serialize, Deserialize)]
pub enum UsbControl {
    Attach { key: String, allow_unmount: bool },
    Detach(String),
}

pub struct Machine {
    disk: PathBuf,
    directory: PathBuf,
    snapshot: Snapshot,
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(temporary.as_file_mut(), value)?;
    temporary.persist(path)?;
    Ok(())
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(error) => Err(error),
    }
}

impl Machine {
    pub fn launch(
        cmd: &Command,
        windows_guest: bool,
        hardware: Hardware,
        clipboard: bool,
        disk: &Path,
        lock: File,
        booted_with_iso: bool,
        agent_install_iso: Option<&Path>,
        ram: String,
        vcpus: u32,
    ) -> io::Result<Self> {
        let directory = runtime::disk_state_dir(disk)?;
        private_dir(&directory)?;
        let start = tempfile::Builder::new()
            .prefix("start-")
            .tempdir_in(&directory)?;
        let id = start.path().file_name().unwrap().to_os_string();
        write_json(
            &start.path().join("launch.json"),
            &Launch {
                windows_guest,
                hardware,
                clipboard,
                program: cmd.get_program().to_os_string(),
                args: cmd.get_args().map(OsString::from).collect(),
                booted_with_iso,
                agent_install_iso: agent_install_iso.map(Path::to_owned),
                ram,
                vcpus,
            },
        )?;

        // Keep the worker on this version even if an update replaced the executable.
        #[cfg(target_os = "linux")]
        let executable = PathBuf::from("/proc/self/exe");
        #[cfg(not(target_os = "linux"))]
        let executable = std::env::current_exe()?;
        let mut worker = Command::new(&executable);
        worker
            .arg("--session-worker")
            .arg(disk)
            .arg(start.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // setsid is async-signal-safe and removes the controlling terminal.
            unsafe {
                worker.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            worker.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }

        // The worker owns the disk lock for the whole lifetime of QEMU.
        drop(lock);
        let mut child = worker.spawn().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("No se pudo iniciar el proceso de sesión: {error}"),
            )
        })?;
        thread::spawn(move || {
            let _ = child.wait();
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match read_json::<Result<(), String>>(&start.path().join("ready.json")) {
                Ok(Ok(())) => {
                    return Self::connect(disk)
                        .filter(|machine| machine.snapshot.id == id)
                        .ok_or_else(|| io::Error::other("QEMU se cerró al iniciar"));
                }
                Ok(Err(error)) => return Err(io::Error::other(error)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                // The worker may still be completing the launch.
                let _ = start.keep();
                return Err(io::Error::other(
                    "QEMU aún no responde. Actualiza el inventario para comprobar su estado.",
                ));
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    pub fn connect(disk: &Path) -> Option<Self> {
        let directory = runtime::disk_state_dir(disk).ok()?;
        let snapshot = read_json(&directory.join("state.json")).ok()?;
        runtime::disk_locked(disk).ok()?.then(|| Self {
            disk: disk.to_owned(),
            directory,
            snapshot,
        })
    }

    pub fn paused(&self) -> bool {
        self.snapshot.paused
    }
    pub fn booted_with_iso(&self) -> bool {
        self.snapshot.booted_with_iso
    }
    pub fn network(&self) -> &crate::network::Network {
        &self.snapshot.network
    }

    pub fn network_mac(&self) -> Option<String> {
        let cfg = vm::read_config(&self.disk.with_extension("json")).ok()?;
        vm::network_mac(&self.disk, &cfg).ok().flatten()
    }
    pub fn charts(&self) -> &[Chart] {
        &self.snapshot.charts
    }
    pub fn logs(&self) -> Vec<String> {
        self.snapshot.logs.clone()
    }

    pub fn finished(&mut self) -> bool {
        if let Some(current) =
            Self::connect(&self.disk).filter(|m| m.snapshot.id == self.snapshot.id)
        {
            self.snapshot = current.snapshot;
            false
        } else {
            true
        }
    }

    pub fn usb(&self) -> Option<&[crate::usb::Attached]> {
        self.snapshot.usb.as_deref()
    }

    pub fn control_usb(&self, control: UsbControl) -> io::Result<()> {
        if self.usb().is_none() {
            return Err(io::Error::other(
                "Vuelve a iniciar la VM para habilitar USB",
            ));
        }
        self.send_control("usb", Some(control))
    }

    pub fn control(&mut self, action: &str) -> io::Result<()> {
        self.send_control(action, None)
    }

    fn send_control(&self, action: &str, usb: Option<UsbControl>) -> io::Result<()> {
        let request = tempfile::Builder::new()
            .prefix("control-")
            .tempdir_in(&self.directory)?;
        write_json(
            &request.path().join("request.json"),
            &Control {
                id: self.snapshot.id.clone(),
                action: action.to_owned(),
                usb,
            },
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match read_json::<Result<(), String>>(&request.path().join("response.json")) {
                Ok(result) => return result.map_err(io::Error::other),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("La VM no respondió al control solicitado"));
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
}

pub fn worker(disk: &Path, start: &Path) -> io::Result<()> {
    let result = supervise(disk, start);
    if let Err(error) = &result {
        let _ = write_json(&start.join("ready.json"), &Err::<(), _>(error.to_string()));
    }
    result
}

pub fn saved_logs(disk: &Path) -> io::Result<Vec<String>> {
    let dir = runtime::disk_state_dir(disk)?;
    // An interrupted supervisor can leave its last live snapshot on disk.
    if let Ok(snapshot) = read_json::<Snapshot>(&dir.join("state.json")) {
        return Ok(snapshot.logs);
    }
    read_json(&dir.join("last-log.json"))
}

fn supervise(disk: &Path, start: &Path) -> io::Result<()> {
    let lock = runtime::lock_disk(disk)?;
    let directory = runtime::disk_state_dir(disk)?;
    record(&directory, "Inicio solicitado");
    let result = run_session(&directory, start, lock.try_clone()?);
    record(
        &directory,
        &match &result {
            Ok(()) => "Sesión terminada".into(),
            Err(e) => format!("Error de sesión: {e}"),
        },
    );
    if let Err(error) = &result {
        write_json(
            &directory.join("last-log.json"),
            &vec![format!("Error de sesión: {error}")],
        )?;
    }
    result
}

fn run_session(directory: &Path, start: &Path, lock: File) -> io::Result<()> {
    let state = directory.join("state.json");
    match fs::remove_file(&state) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let launch: Launch = read_json(&start.join("launch.json"))?;
    let mut cmd = Command::new(launch.program);
    let nat_rules = launch
        .args
        .windows(2)
        .find(|pair| pair[0] == "-netdev" && pair[1].to_string_lossy().starts_with("user,"))
        .map(|pair| {
            pair[1]
                .to_string_lossy()
                .split(',')
                .filter_map(|opt| {
                    let (proto, rule) = opt.strip_prefix("hostfwd=")?.split_once(':')?;
                    let (host, port) = rule.split_once("-:")?;
                    Some(format!("{} {host} → VM:{port}", proto.to_uppercase()))
                })
                .collect::<Vec<_>>()
        });
    cmd.args(launch.args);
    let agent_seed = match launch.agent_install_iso.as_deref() {
        Some(image) => vm::prepare_guest_agent(&mut cmd, image),
        None => Ok(None),
    };
    let network = std::sync::Arc::new(std::sync::Mutex::new(crate::network::Network::default()));
    #[cfg(unix)]
    let _agent = crate::network::agent::attach(&mut cmd, launch.windows_guest, network.clone())?;
    if launch.clipboard {
        // On Unix the guest-agent channel already adds the VirtIO Serial controller.
        #[cfg(not(unix))]
        cmd.args(["-device", "virtio-serial-pci"]);
        cmd.args([
            "-chardev",
            "qemu-vdagent,id=kemuclipboard,clipboard=on,mouse=off",
            "-device",
            "virtserialport,chardev=kemuclipboard,name=com.redhat.spice.0",
        ]);
    }
    let hw = launch.hardware;
    let persistent = directory.join("hardware");
    if hw.uefi || hw.tpm2 {
        private_dir(&persistent)?;
    }
    if hw.uefi {
        crate::hardware::pflash(&mut cmd, &persistent, hw.secure_boot)?;
    }
    let _tpm = if hw.tpm2 {
        Some(crate::hardware::tpm(&mut cmd, &persistent)?)
    } else {
        None
    };
    let mut qemu = runtime::Qemu::launch(
        &mut cmd,
        lock,
        launch.booted_with_iso,
        launch.ram,
        launch.vcpus,
    )?;
    match &agent_seed {
        Ok(Some(_)) => qemu.record("Medio de instalación del agente invitado conectado"),
        Err(error) => qemu.record(&format!("No se pudo preparar el agente invitado: {error}")),
        _ => (),
    }
    let id = start.file_name().unwrap().to_os_string();
    let publish = |qemu: &runtime::Qemu| {
        let mut network = network.lock().unwrap().clone();
        network.nat_rules.clone_from(&nat_rules);
        if network.ips.is_empty() {
            network.ips = qemu.metrics.guest_ips();
        }
        write_json(
            &state,
            &Snapshot {
                id: id.clone(),
                paused: qemu.paused,
                booted_with_iso: qemu.booted_with_iso,
                network,
                usb: Some(qemu.usb_devices()),
                charts: qemu
                    .metrics
                    .charts(qemu.assigned_vcpus, vm::ram_mib(&qemu.assigned_ram)),
                logs: qemu.logs(),
            },
        )
    };
    let result = (|| {
        publish(&qemu)?;
        record(directory, "VM iniciada");
        // The UI may have closed before QEMU finished starting.
        let _ = write_json(&start.join("ready.json"), &Ok::<_, String>(()));
        let mut last_sample = Instant::now();
        while !qemu.finished() {
            let changed = handle_controls(&directory, &id, &mut qemu) | qemu.poll_usb();
            if changed || last_sample.elapsed() >= Duration::from_secs(1) {
                if last_sample.elapsed() >= Duration::from_secs(1) {
                    qemu.sample();
                    last_sample = Instant::now();
                }
                // Keep QEMU running if a snapshot cannot be saved temporarily.
                let _ = publish(&qemu);
            }
            thread::sleep(Duration::from_millis(80));
        }
        Ok(())
    })();
    write_json(&directory.join("last-log.json"), &qemu.logs())?;
    fs::remove_file(&state)?;
    result
}

fn handle_controls(directory: &Path, id: &OsString, qemu: &mut runtime::Qemu) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    let mut changed = false;
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("control-") {
            continue;
        }
        let request = entry.path().join("request.json");
        let Ok(control) = read_json::<Control>(&request) else {
            continue;
        };
        if fs::remove_file(request).is_err() {
            continue;
        }
        let result = if &control.id == id {
            changed = true;
            match control.usb {
                Some(UsbControl::Attach { key, allow_unmount }) if control.action == "usb" => {
                    qemu.attach_usb(&key, allow_unmount)
                }
                Some(UsbControl::Detach(id)) if control.action == "usb" => qemu.detach_usb(&id),
                _ => qemu.control(&control.action),
            }
            .map_err(|e| e.to_string())
        } else {
            Err("La sesión de la VM ha cambiado".into())
        };
        if result.is_ok() {
            record(
                directory,
                match control.action.as_str() {
                    "shutdown" => "Apagado solicitado",
                    "quit" => "Apagado forzado solicitado",
                    "reset" => "Reinicio solicitado",
                    "pause" | "stop" if qemu.paused => "VM pausada",
                    "pause" => "VM reanudada",
                    "resume" => "Reanudación solicitada",
                    other => other,
                },
            );
        }
        let _ = write_json(&entry.path().join("response.json"), &result);
    }
    changed
}

#[test]
#[ignore = "requiere qemu-system-x86_64 y sockets locales"]
fn preserves_final_logs_and_launch_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = tmp.path().join("test.qcow2");
    let dir = runtime::disk_state_dir(&disk).unwrap();
    fs::create_dir_all(&dir).unwrap();
    let start = tempfile::tempdir_in(dir).unwrap();
    let mut launch = Launch {
        windows_guest: false,
        hardware: Hardware::default(),
        clipboard: false,
        program: "qemu-system-x86_64".into(),
        args: [
            "-accel",
            "tcg",
            "-display",
            "none",
            "-nodefaults",
            "-m",
            "128M",
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
        booted_with_iso: false,
        agent_install_iso: None,
        ram: "128M".into(),
        vcpus: 1,
    };
    write_json(&start.path().join("launch.json"), &launch).unwrap();
    thread::scope(|scope| {
        let handle = scope.spawn(|| supervise(&disk, start.path()));
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut machine = loop {
            if let Some(m) = Machine::connect(&disk) {
                break m;
            }
            assert!(Instant::now() < deadline && !handle.is_finished());
            thread::sleep(Duration::from_millis(40));
        };
        machine.control("quit").unwrap();
        handle.join().unwrap().unwrap();
    });
    assert!(
        saved_logs(&disk)
            .unwrap()
            .iter()
            .any(|l| l.contains("QEMU finalizó"))
    );
    launch.program = "kemu-missing-test-executable".into();
    write_json(&start.path().join("launch.json"), &launch).unwrap();
    assert!(supervise(&disk, start.path()).is_err());
    assert!(saved_logs(&disk).unwrap()[0].contains("Error de sesión"));
}

pub fn history(directory: &Path) -> io::Result<Vec<String>> {
    match read_json(&directory.join("history.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result,
    }
}

fn record(directory: &Path, event: &str) {
    let persist = || -> io::Result<()> {
        private_dir(directory)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("history.lock"))?;
        lock.lock()?;
        let mut events = history(directory)?;
        events.push(format!(
            "{} · {}",
            jiff::Timestamp::now(),
            event
                .chars()
                .filter(|c| !c.is_control())
                .take(512)
                .collect::<String>()
        ));
        events.drain(..events.len().saturating_sub(64));
        write_json(&directory.join("history.json"), &events)
    };
    if let Err(e) = persist() {
        eprintln!("No se pudo guardar el historial: {e}");
    }
}

pub fn record_disk(disk: &Path, event: &str) {
    if let Ok(directory) = runtime::disk_state_dir(disk) {
        record(&directory, event);
    }
}

#[test]
fn keeps_last_64_history_entries() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..67 {
        record(dir.path(), &format!("evento {i}"));
    }
    let entries = history(dir.path()).unwrap();
    assert_eq!(entries.len(), 64);
    assert!(entries.first().unwrap().ends_with("evento 3"));
    assert!(entries.last().unwrap().ends_with("evento 66"));
}

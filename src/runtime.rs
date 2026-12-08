use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
};

pub struct Qemu {
    child: Child,
    monitor: BufReader<ChildStdout>,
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
        let monitor = BufReader::new(child.stdout.take().unwrap());
        let mut machine = Self {
            child,
            monitor,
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
    fn message(&mut self) -> io::Result<Value> {
        let mut line = String::new();
        if self.monitor.read_line(&mut line)? == 0 {
            return Err(io::Error::other("QEMU cerró el monitor"));
        }
        Ok(serde_json::from_str(&line)?)
    }
    fn command(&mut self, name: &str) -> io::Result<()> {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"execute":name}))?;
        input.flush()?;
        loop {
            let msg = self.message()?;
            if let Some(err) = msg.get("error") {
                return Err(io::Error::other(err.to_string()));
            }
            if let Some(ev) = msg["event"].as_str() {
                self.record(ev);
            }
            if msg.get("return").is_some() {
                self.record(name);
                return Ok(());
            }
        }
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

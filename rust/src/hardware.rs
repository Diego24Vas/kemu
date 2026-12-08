use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

fn firmware(secure: bool) -> io::Result<Value> {
    let mut paths = Vec::new();
    for dir in ["/etc/qemu/firmware", "/usr/share/qemu/firmware"] {
        if let Ok(entries) = fs::read_dir(dir) {
            let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
            files.sort();
            paths.extend(files);
        }
    }
    let mut seen = std::collections::HashSet::new();
    for path in paths {
        if path.extension().is_none_or(|e| e != "json")
            || !seen.insert(path.file_name().unwrap().to_owned())
        {
            continue;
        }
        let Some(v) = fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        else {
            continue;
        };
        let has = |name| {
            v["features"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == name))
        };
        let q35 = v["targets"].as_array().is_some_and(|a| {
            a.iter().any(|t| {
                t["architecture"] == "x86_64"
                    && t["machines"].as_array().is_some_and(|m| {
                        m.iter()
                            .any(|s| matches!(s.as_str(), Some("pc-q35-*" | "q35" | "pc-*")))
                    })
            })
        });
        let m = &v["mapping"];
        if q35
            && m["device"] == "flash"
            && has("secure-boot") == secure
            && has("enrolled-keys") == secure
            && ["executable", "nvram-template"].iter().all(|k| {
                matches!(m[k]["format"].as_str(), Some("raw" | "qcow2"))
                    && m[k]["filename"]
                        .as_str()
                        .is_some_and(|p| Path::new(p).is_file())
            })
        {
            return Ok(m.clone());
        }
    }
    Err(io::Error::other(
        "Falta firmware OVMF x86_64/Q35 compatible con la selección de Secure Boot. Instala OVMF con sus descriptores de QEMU.",
    ))
}

pub fn check_firmware(dir: &Path, secure: bool) -> io::Result<()> {
    let profile = if secure { "ovmf-secure" } else { "ovmf" };
    let mapping = match fs::File::open(dir.join(format!("{profile}.json"))) {
        Ok(file) => serde_json::from_reader(file)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => firmware(secure)?,
        Err(e) => return Err(e),
    };
    for key in ["executable", "nvram-template"] {
        let vars = dir.join(format!("{profile}.vars"));
        if key == "nvram-template" && vars.exists() {
            fs::OpenOptions::new().read(true).write(true).open(vars)?;
        } else {
            let path = mapping[key]["filename"]
                .as_str()
                .ok_or_else(|| io::Error::other("Ruta OVMF inválida"))?;
            fs::File::open(path).map_err(|e| io::Error::other(format!("{path}: {e}")))?;
        }
    }
    Ok(())
}

fn copy_once(src: &Path, dst: &Path) -> io::Result<()> {
    if !dst.exists() {
        let mut temp = tempfile::NamedTempFile::new_in(dst.parent().unwrap())?;
        io::copy(&mut fs::File::open(src)?, temp.as_file_mut())?;
        temp.persist_noclobber(dst)?;
    }
    Ok(())
}

pub fn pflash(cmd: &mut Command, dir: &Path, secure: bool) -> io::Result<()> {
    let profile = if secure { "ovmf-secure" } else { "ovmf" };
    let manifest = dir.join(format!("{profile}.json"));
    let mapping: Value = if manifest.exists() {
        serde_json::from_reader(fs::File::open(&manifest)?)?
    } else {
        let m = firmware(secure)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, &m)?;
        tmp.persist_noclobber(manifest)?;
        m
    };
    if secure {
        cmd.args(["-global", "driver=cfi.pflash01,property=secure,value=on"]);
    }
    for (key, readonly) in [("executable", true), ("nvram-template", false)] {
        let entry = &mapping[key];
        let src = PathBuf::from(
            entry["filename"]
                .as_str()
                .ok_or_else(|| io::Error::other("Ruta de firmware inválida"))?,
        );
        let file = if readonly {
            src
        } else {
            let dst = dir.join(format!("{profile}.vars"));
            copy_once(&src, &dst)?;
            dst
        };
        cmd.args([
            "-drive",
            &format!(
                "if=pflash,format={},readonly={},file={}",
                entry["format"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("Formato OVMF inválido"))?,
                if readonly { "on" } else { "off" },
                file.display().to_string().replace(',', ",,")
            ),
        ]);
    }
    Ok(())
}

pub struct Tpm {
    child: Child,
    _socket_dir: tempfile::TempDir,
}
impl Drop for Tpm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
pub fn tpm(cmd: &mut Command, dir: &Path) -> io::Result<Tpm> {
    if !cfg!(target_os = "linux") {
        return Err(io::Error::other("El backend TPM de Kemu requiere Linux."));
    }
    let state = dir.join("tpm2");
    fs::create_dir_all(&state)?;
    let sockets = tempfile::tempdir()?;
    let socket = sockets.path().join("ctrl");
    let child = Command::new("swtpm")
        .current_dir(&state)
        .args([
            "socket",
            "--tpm2",
            "--tpmstate",
            "dir=.",
            "--ctrl",
            &format!("type=unixio,path={}", socket.display()),
            "--terminate",
        ])
        .spawn()
        .map_err(|e| io::Error::other(format!("No se pudo iniciar swtpm: {e}")))?;
    let mut tpm = Tpm {
        child,
        _socket_dir: sockets,
    };
    let start = Instant::now();
    while !socket.exists() {
        if tpm.child.try_wait()?.is_some() || start.elapsed() > Duration::from_secs(3) {
            return Err(io::Error::other("swtpm no pudo abrir su socket de control"));
        }
        thread::sleep(Duration::from_millis(10));
    }
    cmd.args([
        "-chardev",
        &format!(
            "socket,id=tpmsock,path={}",
            socket.display().to_string().replace(',', ",,")
        ),
        "-tpmdev",
        "emulator,id=tpm0,chardev=tpmsock",
        "-device",
        "tpm-crb,tpmdev=tpm0",
    ]);
    Ok(tpm)
}

#[test]
#[ignore = "requiere QEMU, OVMF y swtpm en Linux"]
fn boots_q35_with_persistent_firmware_and_tpm() {
    use std::io::Write;
    use std::process::Stdio;
    let state = tempfile::tempdir().unwrap();
    for secure in [true, true, false] {
        let mut cmd = Command::new("qemu-system-x86_64");
        cmd.args([
            "-machine",
            "q35,smm=on",
            "-accel",
            "tcg",
            "-m",
            "256",
            "-display",
            "none",
            "-nodefaults",
            "-qmp",
            "stdio",
        ]);
        pflash(&mut cmd, state.path(), secure).unwrap();
        let _tpm = tpm(&mut cmd, state.path()).unwrap();
        let mut qemu = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = qemu.stdin.take().unwrap();
        thread::sleep(Duration::from_secs(1));
        for command in ["qmp_capabilities", "query-tpm", "query-status", "quit"] {
            writeln!(input, "{}", serde_json::json!({"execute":command})).unwrap();
        }
        drop(input);
        let out = qemu.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let output = String::from_utf8_lossy(&out.stdout);
        let replies: Vec<Value> = output
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        assert!(
            replies.iter().any(|r| r["return"][0]["model"] == "tpm-crb"),
            "{output}"
        );
        assert!(
            replies.iter().any(|r| r["return"]["running"] == true),
            "{output}"
        );
    }
    assert!(state.path().join("tpm2/tpm2-00.permall").is_file());
}

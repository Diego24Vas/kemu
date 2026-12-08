use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Network {
    pub ips: Vec<IpAddr>,
    pub ports: Option<Vec<u16>>,
}

#[cfg(unix)]
pub mod agent {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        collections::BTreeSet,
        io::{self, BufRead, BufReader, Read, Write},
        os::unix::net::UnixStream,
        path::Path,
        process::{Command, Stdio},
        sync::{Arc, Mutex},
        thread,
        time::Duration,
    };

    struct Agent(BufReader<UnixStream>);
    impl Agent {
        fn call(&mut self, name: &str, args: Value) -> io::Result<Value> {
            let socket = self.0.get_mut();
            writeln!(socket, "{}", json!({"execute":name,"arguments":args}))?;
            let mut line = Vec::new();
            (&mut self.0).take(2_000_000).read_until(b'\n', &mut line)?;
            let response: Value = serde_json::from_slice(&line)?;
            response
                .get("return")
                .cloned()
                .ok_or_else(|| io::Error::other("Operación no disponible en el agente"))
        }

        fn listeners(&mut self, windows: bool) -> io::Result<Vec<u16>> {
            let (path, args) = if windows {
                (
                    "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
                    vec![
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "$ErrorActionPreference='Stop'; [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() | ForEach-Object {$_.Port}",
                    ],
                )
            } else {
                ("ss", vec!["-H", "-ltn"])
            };
            let job = self.call(
                "guest-exec",
                json!({"path":path,"arg":args,"capture-output":true}),
            )?;
            let pid = job["pid"]
                .as_u64()
                .ok_or_else(|| io::Error::other("PID inválido"))?;
            for _ in 0..25 {
                thread::sleep(Duration::from_millis(200));
                let result = self.call("guest-exec-status", json!({"pid":pid}))?;
                if result["exited"] != true {
                    continue;
                }
                if result["exitcode"] != 0 || result["out-truncated"] == true {
                    break;
                }
                let encoded = result["out-data"].as_str().unwrap_or("");
                let mut decoder = Command::new("base64")
                    .arg("-d")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()?;
                // Write concurrently so large socket tables cannot fill both pipes.
                let mut stdin = decoder.stdin.take().unwrap();
                let output = thread::scope(|s| {
                    s.spawn(move || stdin.write_all(encoded.as_bytes()));
                    decoder.wait_with_output()
                })?;
                if !output.status.success() {
                    break;
                }
                let ports = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(|line| {
                        if windows {
                            line.trim().parse().ok()
                        } else {
                            line.split_whitespace()
                                .nth(3)?
                                .rsplit(':')
                                .next()?
                                .parse()
                                .ok()
                        }
                    })
                    .collect::<BTreeSet<_>>();
                return Ok(ports.into_iter().collect());
            }
            Err(io::Error::other("Puertos no disponibles"))
        }
    }

    fn sample(path: &Path, windows: bool) -> io::Result<Network> {
        let mut sock = UnixStream::connect(path)?;
        sock.set_read_timeout(Some(Duration::from_secs(2)))?;
        sock.set_write_timeout(Some(Duration::from_secs(2)))?;
        // Discard partial requests and replies from a disconnected or rebooted agent.
        let token = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        sock.write_all(&[255])?;
        writeln!(
            sock,
            "{}",
            json!({"execute":"guest-sync-delimited","arguments":{"id":token}})
        )?;
        let mut agent = Agent(BufReader::new(sock));
        let mut discarded = Vec::new();
        (&mut agent.0)
            .take(2_000_000)
            .read_until(255, &mut discarded)?;
        let mut reply = String::new();
        (&mut agent.0).take(4096).read_line(&mut reply)?;
        if serde_json::from_str::<Value>(&reply)?["return"] != token {
            return Err(io::Error::other("Agente sin sincronizar"));
        }
        let interfaces = agent.call("guest-network-get-interfaces", json!({}))?;
        let ips = interfaces
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|i| i["ip-addresses"].as_array().into_iter().flatten())
            .filter_map(|a| a["ip-address"].as_str()?.parse::<IpAddr>().ok())
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(Network {
            ips,
            ports: agent.listeners(windows).ok(),
        })
    }

    #[test]
    #[ignore = "requiere qemu-ga, ss y sockets locales"]
    fn reads_real_agent_listener() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("agent.sock");
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut child = Command::new("qemu-ga")
            .args(["-m", "unix-listen", "-p"])
            .arg(&socket)
            .arg("-t")
            .arg(dir.path())
            .arg("-f")
            .arg(dir.path().join("pid"))
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let result = sample(&socket, false);
        let _ = child.kill();
        let _ = child.wait();
        let result = result.unwrap();
        assert!(result.ports.unwrap().contains(&port));
        assert!(result.ips.iter().all(|ip| !ip.is_loopback()));
    }

    pub fn attach(
        cmd: &mut Command,
        windows: bool,
        current: Arc<Mutex<Network>>,
    ) -> io::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("guest.sock");
        cmd.args([
            "-chardev",
            &format!(
                "socket,id=kemuagent,path={},server=on,wait=off",
                path.display().to_string().replace(',', ",,")
            ),
            "-device",
            "virtio-serial-pci",
            "-device",
            "virtserialport,chardev=kemuagent,name=org.qemu.guest_agent.0",
        ]);
        thread::spawn(move || {
            while path.parent().is_some_and(Path::is_dir) {
                *current.lock().unwrap() = sample(&path, windows).unwrap_or_default();
                thread::sleep(Duration::from_secs(5));
            }
        });
        Ok(dir)
    }
}

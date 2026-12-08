use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, net::IpAddr};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Listener {
    pub port: u16,
    pub address: String,
    pub process: Option<String>,
    pub pid: Option<u32>,
    pub user: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Network {
    pub ips: Vec<IpAddr>,
    #[serde(default)]
    pub prefixes: BTreeMap<IpAddr, u8>,
    pub ports: Option<Vec<u16>>,
    #[serde(default)]
    pub listeners: Vec<Listener>,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub nat_rules: Option<Vec<String>>,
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

        fn listeners(&mut self, windows: bool) -> io::Result<Vec<Listener>> {
            let (path, args) = if windows {
                (
                    "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
                    vec![
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        r#"$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); $procs=@{}; Get-Process -IncludeUserName -ErrorAction SilentlyContinue | ForEach-Object {$procs[$_.Id]=$_}; $items=@(Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | ForEach-Object {$p=$procs[[int]$_.OwningProcess]; @{port=$_.LocalPort;address=$_.LocalAddress;pid=$_.OwningProcess;process=$p.ProcessName;user=$p.UserName}}); ConvertTo-Json -InputObject $items -Compress"#,
                    ],
                )
            } else {
                (
                    "sh",
                    vec![
                        "-c",
                        "ss -H -ltnp || exit 1; echo @USERS; ps -eo pid=,user= || true",
                    ],
                )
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
                let text = String::from_utf8_lossy(&output.stdout);
                let mut listeners: Vec<Listener> = if windows {
                    serde_json::from_str(text.trim())?
                } else {
                    linux_listeners(&text)?
                };
                listeners
                    .sort_by(|a, b| (a.port, &a.address, a.pid).cmp(&(b.port, &b.address, b.pid)));
                return Ok(listeners);
            }
            Err(io::Error::other("Puertos no disponibles"))
        }
    }

    fn linux_listeners(text: &str) -> io::Result<Vec<Listener>> {
        let (sockets, users) = text
            .split_once("@USERS")
            .ok_or_else(|| io::Error::other("Muestra incompleta"))?;
        let users: BTreeMap<_, _> = users
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                Some((fields.next()?.parse::<u32>().ok()?, fields.next()?))
            })
            .collect();
        let mut listeners = Vec::new();
        for line in sockets.lines() {
            let Some((address, port)) = line
                .split_whitespace()
                .nth(3)
                .and_then(|s| s.rsplit_once(':'))
            else {
                continue;
            };
            let Ok(port) = port.parse() else { continue };
            let base = Listener {
                port,
                address: address.trim_matches(['[', ']']).into(),
                ..Default::default()
            };
            let mut count = 0;
            for entry in line.split("(\"").skip(1) {
                let Some((name, fields)) = entry.split_once("\",pid=") else {
                    continue;
                };
                let pid = fields.split(',').next().and_then(|s| s.parse().ok());
                listeners.push(Listener {
                    process: Some(name.into()),
                    pid,
                    user: pid.and_then(|id| users.get(&id).map(|u| u.to_string())),
                    ..base.clone()
                });
                count += 1;
            }
            if count == 0 {
                listeners.push(base);
            }
        }
        Ok(listeners)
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
        let prefixes = interfaces
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|i| i["ip-addresses"].as_array().into_iter().flatten())
            .filter_map(|address| {
                let ip = address["ip-address"].as_str()?.parse::<IpAddr>().ok()?;
                if ip.is_loopback() || ip.is_unspecified() {
                    return None;
                }
                let prefix = address["prefix"]
                    .as_u64()
                    .filter(|prefix| *prefix <= if ip.is_ipv4() { 32 } else { 128 })
                    .map(|prefix| prefix as u8);
                Some((ip, prefix))
            })
            .collect::<BTreeMap<_, _>>();
        let listeners = agent.listeners(windows).ok();
        Ok(Network {
            ips: prefixes.keys().copied().collect(),
            prefixes: prefixes
                .into_iter()
                .filter_map(|(ip, prefix)| Some((ip, prefix?)))
                .collect(),
            ports: listeners.as_ref().map(|list| {
                list.iter()
                    .map(|item| item.port)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            }),
            listeners: listeners.unwrap_or_default(),
            ..Default::default()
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
        let socket = result
            .listeners
            .iter()
            .find(|l| l.port == port && l.address == "127.0.0.1")
            .unwrap();
        assert_eq!(socket.pid, Some(std::process::id()));
        assert!(socket.process.is_some() && socket.user.is_some());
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
            let mut previous = None::<BTreeSet<(u16, String)>>;
            let mut events = std::collections::VecDeque::new();
            while path.parent().is_some_and(Path::is_dir) {
                let mut snapshot = sample(&path, windows).unwrap_or_default();
                if snapshot.ports.is_some() {
                    let now: BTreeSet<_> = snapshot
                        .listeners
                        .iter()
                        .map(|s| (s.port, s.address.clone()))
                        .collect();
                    if let Some(old) = previous.replace(now.clone()) {
                        let seconds = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs()
                            % 86400;
                        for (state, changes) in [
                            ("Abierto", now.difference(&old)),
                            ("Cerrado", old.difference(&now)),
                        ] {
                            for (port, address) in changes {
                                events.push_front(format!(
                                    "{:02}:{:02}:{:02} UTC   {state}   {address} · TCP {port}",
                                    seconds / 3600,
                                    seconds / 60 % 60,
                                    seconds % 60
                                ));
                                events.truncate(32);
                            }
                        }
                    }
                }
                snapshot.events = events.iter().cloned().collect();
                *current.lock().unwrap() = snapshot;
                thread::sleep(Duration::from_secs(5));
            }
        });
        Ok(dir)
    }
}

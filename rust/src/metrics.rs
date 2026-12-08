use std::{
    collections::VecDeque,
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessesToUpdate, System};

fn guest_source_ip(frame: &[u8], mac: [u8; 6]) -> Option<IpAddr> {
    if frame.get(6..12)? != mac {
        return None;
    }
    match frame.get(12..14)? {
        [0x08, 0x00] if frame.len() >= 34 && frame[14] >> 4 == 4 => {
            let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&frame[26..30]).ok()?);
            (!ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast())
                .then_some(ip.into())
        }
        [0x86, 0xdd] if frame.len() >= 54 && frame[14] >> 4 == 6 => {
            let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&frame[22..38]).ok()?);
            (!ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast()).then_some(ip.into())
        }
        _ => None,
    }
}

pub struct Metrics {
    system: System,
    history: VecDeque<[f64; 5]>,
    last: Instant,
    previous: u64,
    disk_totals: Option<(u64, u64)>,
    traffic: Option<Arc<AtomicU64>>,
    guest_ips: Arc<Mutex<[Option<IpAddr>; 2]>>,
}

impl Metrics {
    pub fn new(cmd: &mut Command) -> io::Result<Self> {
        let traffic = if cmd.get_args().any(|a| a == "-netdev") {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            let port = listener.local_addr()?.port();
            cmd.args([
                "-chardev",
                &format!("socket,id=traffic,host=127.0.0.1,port={port}"),
                "-object",
                "filter-mirror,id=meter,netdev=n,queue=all,outdev=traffic",
            ]);
            Some(listener)
        } else {
            None
        };
        let mac = cmd
            .get_args()
            .filter_map(|arg| arg.to_str())
            .find_map(|arg| {
                let mac = arg.split(',').find_map(|part| part.strip_prefix("mac="))?;
                mac.split(':')
                    .map(|octet| u8::from_str_radix(octet, 16))
                    .collect::<Result<Vec<_>, _>>()
                    .ok()?
                    .try_into()
                    .ok()
            });
        let guest_ips = Arc::new(Mutex::new([None; 2]));
        let counter = traffic.map(|listener| {
            let counter = Arc::new(AtomicU64::new(0));
            let sink = counter.clone();
            let ips = guest_ips.clone();
            std::thread::spawn(move || {
                if listener.set_nonblocking(true).is_err() {
                    return;
                }
                let start = Instant::now();
                let mut stream = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                && start.elapsed() < Duration::from_secs(30) =>
                        {
                            std::thread::sleep(Duration::from_millis(20))
                        }
                        _ => return,
                    }
                };
                let mut header = [0; 4];
                let mut buf = [0; 8192];
                while stream.read_exact(&mut header).is_ok() {
                    let size = u32::from_be_bytes(header);
                    let mut left = size as usize;
                    // The Ethernet and IP headers fit in the first chunk.
                    let count = left.min(buf.len());
                    if stream.read_exact(&mut buf[..count]).is_err() {
                        return;
                    }
                    left -= count;
                    if let Some(ip) = mac.and_then(|mac| guest_source_ip(&buf[..count], mac)) {
                        let slot = usize::from(ip.is_ipv6());
                        let mut addresses = ips.lock().unwrap();
                        if !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
                            || addresses[slot].is_none()
                        {
                            addresses[slot] = Some(ip);
                        }
                    }
                    while left > 0 {
                        let count = left.min(buf.len());
                        if stream.read_exact(&mut buf[..count]).is_err() {
                            return;
                        }
                        left -= count;
                    }
                    sink.fetch_add(size as u64, Ordering::Relaxed);
                }
            });
            counter
        });
        Ok(Self {
            system: System::new(),
            history: VecDeque::new(),
            last: Instant::now(),
            previous: 0,
            disk_totals: None,
            traffic: counter,
            guest_ips,
        })
    }
    pub fn guest_ips(&self) -> Vec<IpAddr> {
        self.guest_ips
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .copied()
            .collect()
    }

    pub fn sample(&mut self, id: u32) {
        let elapsed = self.last.elapsed();
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let pid = Pid::from_u32(id);
        self.system
            .refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        if let Some(p) = self.system.process(pid) {
            let bytes = self
                .traffic
                .as_ref()
                .map_or(0, |c| c.load(Ordering::Relaxed));
            let rate = (bytes - self.previous) as f64 / elapsed.as_secs_f64() / 1024.;
            self.previous = bytes;
            if self.history.len() == 32 {
                self.history.pop_front();
            }
            let disk = p.disk_usage();
            let totals = (disk.total_read_bytes, disk.total_written_bytes);
            let previous = self.disk_totals.replace(totals).unwrap_or(totals);
            let divisor = elapsed.as_secs_f64() * 1024.;
            self.history.push_back([
                p.cpu_usage() as f64,
                p.memory() as f64 / 1048576.,
                rate,
                totals.0.saturating_sub(previous.0) as f64 / divisor,
                totals.1.saturating_sub(previous.1) as f64 / divisor,
            ]);
        }
        self.last = Instant::now();
    }
    pub fn charts(&self, vcpus: u32, ram_mib: f64) -> Vec<Chart> {
        let Some(sample) = self.history.back() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for (i, (icon, title, unit)) in [
            ("\u{f2db}", "CPU QEMU", "%"),
            ("\u{efc5}", "RAM en host", "MiB"),
            ("\u{f0e8}", "Red RX+TX", "KiB/s"),
            ("\u{f019}", "Disco · lectura", "KiB/s"),
            ("\u{f093}", "Disco · escritura", "KiB/s"),
        ]
        .into_iter()
        .enumerate()
        {
            let scale = match i {
                0 => f64::from(vcpus) * 100.,
                1 => ram_mib,
                _ => self.history.iter().map(|v| v[i]).fold(1., f64::max).ceil(),
            };
            let value = if i == 0 {
                format!("{:.1} %", (sample[i] / scale).clamp(0., 1.) * 100.)
            } else if i == 1 && sample[i] >= 1024. {
                format!("{:.2} GiB", sample[i] / 1024.)
            } else if i >= 2 && sample[i] >= 1024. {
                format!("{:.2} MiB/s", sample[i] / 1024.)
            } else {
                format!("{:.1} {unit}", sample[i])
            };
            lines.push(Chart {
                icon: icon.into(),
                title: title.into(),
                value,
                scale: if i == 0 {
                    "100 %".into()
                } else if i == 1 && scale >= 1024. {
                    format!("{:.2} GiB", scale / 1024.)
                } else if i == 1 && scale < 1. {
                    format!("{:.0} KiB", scale * 1024.)
                } else if i >= 2 && scale >= 1024. {
                    format!("{:.2} MiB/s", scale / 1024.)
                } else {
                    format!("{scale:.0} {unit}")
                },
                samples: self
                    .history
                    .iter()
                    .map(|point| (point[i] / scale).clamp(0., 1.))
                    .collect(),
            });
        }
        lines
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Chart {
    pub icon: String,
    pub title: String,
    pub value: String,
    pub scale: String,
    pub samples: Vec<f64>,
}

#[test]
fn cpu_and_ram_use_assigned_limits_instead_of_observed_peaks() {
    let mut metrics = Metrics::new(&mut Command::new("qemu")).unwrap();
    metrics
        .history
        .extend([[0., 0., 0., 0., 0.], [50., 512., 3., 0., 0.]]);
    assert_eq!(metrics.charts(2, 2048.)[0].value, "25.0 %");
    metrics
        .history
        .extend([[200., 2048., 0., 0., 0.], [210., 2200., 0., 0., 0.]]);
    let charts = metrics.charts(2, 2048.);
    assert_eq!(charts[0].scale, "100 %");
    assert_eq!(charts[0].value, "100.0 %");
    assert_eq!(charts[1].scale, "2.00 GiB");
    assert_eq!(charts[0].samples, [0., 0.25, 1., 1.]);
    assert_eq!(charts[1].samples, [0., 0.25, 1., 1.]);
    assert_eq!(charts[2].scale, "3 KiB/s");
}

#[test]
fn throughput_uses_mib_per_second_for_large_rates() {
    let mut metrics = Metrics::new(&mut Command::new("qemu")).unwrap();
    metrics
        .history
        .extend([[0., 0., 0., 0., 330594.], [0., 0., 10., 1024., 13881.5]]);
    let charts = metrics.charts(2, 2048.);
    assert_eq!(charts[2].value, "10.0 KiB/s");
    assert_eq!(charts[3].value, "1.00 MiB/s");
    assert_eq!(charts[4].value, "13.56 MiB/s");
    assert_eq!(charts[4].scale, "322.85 MiB/s");
}

#[test]
fn detects_guest_source_without_reporting_gateway_or_unassigned_ip() {
    let mac = [0x52, 0x54, 0, 1, 2, 3];
    let mut frame = [0; 54];
    frame[6..12].copy_from_slice(&mac);
    frame[12..15].copy_from_slice(&[8, 0, 0x45]);
    frame[30..34].copy_from_slice(&[10, 0, 2, 2]);
    assert_eq!(guest_source_ip(&frame, mac), None); // DHCP discovery.
    frame[26..30].copy_from_slice(&[10, 0, 2, 15]);
    assert_eq!(
        guest_source_ip(&frame, mac),
        Some("10.0.2.15".parse().unwrap())
    );
    assert_eq!(guest_source_ip(&frame, [0; 6]), None);
    assert_eq!(guest_source_ip(&frame[..29], mac), None);

    frame[12..15].copy_from_slice(&[0x86, 0xdd, 0x60]);
    let ip: Ipv6Addr = "fec0::1234".parse().unwrap();
    frame[22..38].copy_from_slice(&ip.octets());
    assert_eq!(guest_source_ip(&frame, mac), Some(ip.into()));
}

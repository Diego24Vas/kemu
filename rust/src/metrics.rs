use std::{
    collections::VecDeque,
    io::{self, Read},
    net::TcpListener,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessesToUpdate, System};

pub struct Metrics {
    system: System,
    history: VecDeque<[f64; 5]>,
    last: Instant,
    previous: u64,
    disk_totals: Option<(u64, u64)>,
    traffic: Option<Arc<AtomicU64>>,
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
        let counter = traffic.map(|listener| {
            let counter = Arc::new(AtomicU64::new(0));
            let sink = counter.clone();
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
        })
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

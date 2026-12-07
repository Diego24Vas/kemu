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
    pub fn lines(&self) -> Vec<String> {
        let charts = self.charts();
        if charts.is_empty() {
            return vec!["Midiendo recursos…".into()];
        }
        charts
            .into_iter()
            .take(3)
            .flat_map(|c| [format!("{}  {}", c.title, c.value), c.graph])
            .collect()
    }
    pub fn cpu_above_one_core(&self) -> bool {
        self.history.back().is_some_and(|sample| sample[0] > 100.0)
    }

    pub fn charts(&self) -> Vec<Chart> {
        let Some(sample) = self.history.back() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for (i, (title, unit)) in [
            ("CPU QEMU", "%"),
            ("RAM residente", "MiB"),
            ("Red RX+TX", "KiB/s"),
            ("Disco · lectura", "KiB/s"),
            ("Disco · escritura", "KiB/s"),
        ]
        .into_iter()
        .enumerate()
        {
            let peak = self.history.iter().map(|v| v[i]).fold(1., f64::max);
            let graph = self
                .history
                .iter()
                .map(|v| {
                    ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][(7. * v[i] / peak).round() as usize]
                })
                .collect();
            lines.push(Chart {
                title,
                value: format!("{:.1} {unit}", sample[i]),
                graph,
            });
        }
        lines
    }
}

pub struct Chart {
    pub title: &'static str,
    pub value: String,
    pub graph: String,
}

use super::*;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, IsTerminal, Write},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthChar;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) fn run_with_progress(
    cmd: &mut Command,
    title: &str,
    reports_percentage: bool,
) -> io::Result<Output> {
    if !io::stdout().is_terminal() {
        return cmd.output();
    }
    with_progress(
        title,
        reports_percentage,
        |updates| {
            if !reports_percentage {
                return cmd.output();
            }
            let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
            let stdout = child.stdout.take().unwrap();
            thread::scope(|scope| {
                scope.spawn(|| {
                    for record in BufReader::new(stdout)
                        .split(b'\r')
                        .map_while(std::result::Result::ok)
                    {
                        if let Some(value) = std::str::from_utf8(&record)
                            .ok()
                            .and_then(|line| line.trim().strip_prefix('('))
                            .and_then(|line| line.strip_suffix("/100%)"))
                            .and_then(|line| line.parse::<f64>().ok())
                            .filter(|value| (0. ..=100.).contains(value))
                        {
                            let _ = updates.send(value);
                        }
                    }
                });
                child.wait_with_output()
            })
        },
        |output| output.as_ref().is_ok_and(|output| output.status.success()),
    )
}

pub(super) fn wait_with_progress<T: Send>(
    title: &str,
    work: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T> {
    if !io::stdout().is_terminal() {
        return work();
    }
    with_progress(title, false, |_| work(), io::Result::is_ok)
}

fn with_progress<T: Send>(
    title: &str,
    reports_percentage: bool,
    work: impl FnOnce(&mpsc::Sender<f64>) -> T + Send,
    succeeded: impl FnOnce(&T) -> bool,
) -> T {
    let (updates, progress) = mpsc::channel();
    let started = Instant::now();
    let draw = |percentage: Option<f64>| -> io::Result<()> {
        let (width, _) = terminal::size()?;
        let bar_width = usize::from(width.saturating_sub(10).clamp(1, 40));
        let label = percentage.map_or_else(|| "En curso".into(), |p| format!("{p:5.1}%"));
        let position = (started.elapsed().as_millis() / 100) as usize % bar_width;
        let filled = percentage.map(|p| (p * bar_width as f64 / 100.).floor() as usize);
        let bar: String = (0..bar_width)
            .map(|i| {
                if filled.map_or(i == position, |end| i < end) {
                    '━'
                } else {
                    '─'
                }
            })
            .collect();
        execute!(
            io::stdout(),
            Print("\r"),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(Color::Cyan),
            Print(format!("[{bar}] {label}")),
            ResetColor,
        )
    };
    println!("{title}");
    thread::scope(|scope| {
        let worker = scope.spawn(move || work(&updates));
        let mut percentage = reports_percentage.then_some(0.);
        let _ = draw(percentage);
        loop {
            match progress.recv_timeout(Duration::from_millis(100)) {
                Ok(value) => percentage = Some(value.min(99.9)),
                Err(mpsc::RecvTimeoutError::Timeout) if percentage.is_some() => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let _ = draw(percentage);
        }
        let result = worker.join().unwrap();
        if succeeded(&result) {
            let _ = draw(Some(100.));
        }
        println!();
        result
    })
}

struct Screen;
impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let screen = Self;
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        Ok(screen)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), ResetColor, Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn label(
    out: &mut impl Write,
    x: u16,
    y: u16,
    width: u16,
    value: &str,
    color: Color,
) -> io::Result<()> {
    let mut used = 0usize;
    let safe: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take_while(|c| {
            used += c.width().unwrap_or(0);
            used <= width as usize
        })
        .collect();
    queue!(
        out,
        MoveTo(x, y),
        SetForegroundColor(color),
        Print(safe),
        ResetColor
    )
}

const HOST_REFRESH: Duration = Duration::from_secs(1);
const BODY_TOP: u16 = 2;
const RAM_ICON: &str = "\u{efc5}";

struct HostUsage {
    system: sysinfo::System,
    sampled_at: Instant,
    cpu_ready: bool,
}

impl HostUsage {
    fn new() -> Self {
        let mut system = sysinfo::System::new();
        system.refresh_cpu_usage();
        system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
        Self {
            system,
            sampled_at: Instant::now(),
            cpu_ready: false,
        }
    }

    fn indicators(&mut self, width: u16) -> String {
        if self.sampled_at.elapsed() >= HOST_REFRESH.max(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL) {
            self.system.refresh_cpu_usage();
            self.system
                .refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
            self.sampled_at = Instant::now();
            self.cpu_ready = !self.system.cpus().is_empty();
        }
        let cpu = self
            .cpu_ready
            .then(|| f64::from(self.system.global_cpu_usage()));
        let total = self.system.total_memory();
        let ram = (total > 0).then(|| 100.0 * self.system.used_memory() as f64 / total as f64);
        let percent = |value: Option<f64>| match value.filter(|v| v.is_finite()) {
            Some(value) => format!("{:>3.0}%", value.clamp(0.0, 100.0)),
            None => "  —%".into(),
        };
        let cpu = percent(cpu);
        let ram = percent(ram);
        if width >= 60 {
            format!("Host │  CPU {cpu} │ {RAM_ICON} RAM {ram} │")
        } else {
            format!("Host │{cpu}│{RAM_ICON}{ram}│")
        }
    }
}

// The terminal screens are drawn on one thread and share the same host sample.
thread_local! {
    static HOST_USAGE: std::cell::RefCell<HostUsage> = std::cell::RefCell::new(HostUsage::new());
}

fn draw_header(out: &mut impl Write, width: u16, title: &str) -> io::Result<()> {
    draw_header_with_notice(out, width, title, None).map(|_| ())
}

fn draw_header_with_notice(
    out: &mut impl Write,
    width: u16,
    title: &str,
    notice: Option<&str>,
) -> io::Result<bool> {
    let indicators = HOST_USAGE.with(|usage| usage.borrow_mut().indicators(width));
    let usage_width = indicators
        .chars()
        .filter_map(UnicodeWidthChar::width)
        .sum::<usize>() as u16;
    let mut notice_on_second_row = false;
    if let Some(x) = width.checked_sub(usage_width) {
        label(out, 0, 0, x.saturating_sub(2), title, Color::Cyan)?;
        if let Some(notice) = notice {
            let title_width = unicode_width::UnicodeWidthStr::width(title) as u16;
            let notice_width = unicode_width::UnicodeWidthStr::width(notice) as u16;
            let start = title_width.saturating_add(2);
            let end = x.saturating_sub(2);
            if end.saturating_sub(start) >= notice_width {
                label(
                    out,
                    start + (end - start - notice_width) / 2,
                    0,
                    notice_width,
                    notice,
                    Color::Yellow,
                )?;
            } else {
                notice_on_second_row = true;
                let brief = "Actualización · kemu update";
                label(out, 0, 1, width, brief, Color::Yellow)?;
            }
        }
        label(out, x, 0, usage_width, &indicators, Color::Cyan)?;
    } else {
        label(out, 0, 0, width, title, Color::Cyan)?;
    }
    Ok(notice_on_second_row)
}

fn installation_status(machine: Option<&session::Machine>, windows: bool) -> &'static str {
    match machine {
        Some(m) if m.booted_with_iso() && !m.paused() && windows => {
            "ISO Windows · Al arrancar, pulsa Espacio en la ventana QEMU para iniciar desde DVD"
        }
        Some(m) if m.booted_with_iso() && !m.paused() => "Modo instalación (ISO)",
        _ => "",
    }
}

// Font Awesome glyphs from Nerd Fonts.
const RUNNING_ICON: &str = "\u{f04b}";
const PAUSED_ICON: &str = "\u{f04c}";
const OFF_ICON: &str = "\u{f011}";

fn machine_indicator(machine: Option<&session::Machine>) -> (&'static str, Color) {
    match machine.map(|m| m.paused()) {
        Some(false) => (RUNNING_ICON, Color::Green),
        Some(true) => (PAUSED_ICON, Color::Yellow),
        None => (OFF_ICON, Color::Grey),
    }
}

type SnapshotList = std::result::Result<Vec<vm::Snapshot>, String>;

#[derive(Default)]
struct DiskSummary {
    capacity: Option<u64>,
    occupied: Option<u64>,
    usage_sampled_at: Option<Instant>,
    snapshots: Option<SnapshotList>,
    snapshot_sizes: Vec<Option<u64>>,
}

impl DiskSummary {
    fn read(path: &Path, running: bool, snapshots_supported: bool) -> Self {
        let info = vm::read_disk_info(path, running);
        let snapshots = snapshots_supported.then(|| {
            info.as_ref()
                .map_err(ToString::to_string)
                .and_then(|info| vm::snapshots_from_info(info).map_err(|error| error.to_string()))
                .map_err(|error| format!("No se pudo leer el disco: {error}"))
        });
        let info = info.unwrap_or_default();
        Self {
            capacity: info["virtual-size"].as_u64(),
            occupied: info["actual-size"].as_u64(),
            usage_sampled_at: Some(Instant::now()),
            snapshots,
            snapshot_sizes: Vec::new(),
        }
    }

    fn refresh_live_usage(&mut self, path: &Path) {
        const DISK_REFRESH: Duration = Duration::from_secs(5);
        if self
            .usage_sampled_at
            .is_some_and(|sample| sample.elapsed() < DISK_REFRESH)
        {
            return;
        }
        self.usage_sampled_at = Some(Instant::now());
        if let Ok(info) = vm::read_disk_info(path, true) {
            self.capacity = info["virtual-size"].as_u64();
            self.occupied = info["actual-size"].as_u64();
        }
    }

    fn next_snapshot(&self) -> Option<&vm::Snapshot> {
        self.snapshots
            .as_ref()?
            .as_ref()
            .ok()?
            .get(self.snapshot_sizes.len())
    }
}

struct SnapshotMeasurement {
    path: PathBuf,
    snapshot: vm::Snapshot,
    result: mpsc::Receiver<Option<u64>>,
}

impl SnapshotMeasurement {
    fn start(path: &Path, snapshot: &vm::Snapshot) -> Self {
        let disk = path.to_owned();
        let id = snapshot.id.clone();
        let (send, result) = mpsc::channel();
        thread::spawn(move || {
            let _ = send.send(vm::snapshot_export_size(&disk, &id));
        });
        Self {
            path: path.to_owned(),
            snapshot: snapshot.clone(),
            result,
        }
    }
}

const SNAPSHOTS_UNAVAILABLE: &str = "Snapshots de disco no disponibles.";
const AGENT_INSTALL_HELP: &str = "Si hace falta instalar el agente dentro de la VM:";
const COPY_AGENT_BUTTON: &str = "[F3 Copiar comando]";
const CLIPBOARD_HELP: &str =
    "Texto en ambos sentidos · requiere spice-vdagent o SPICE Guest Tools.";

fn snapshot_timezone() -> (jiff::tz::TimeZone, &'static str) {
    match jiff::tz::TimeZone::try_system() {
        Ok(zone) => (zone, "Hora local"),
        Err(_) => (jiff::tz::TimeZone::UTC, "UTC"),
    }
}

fn snapshot_date(seconds: u32, zone: &jiff::tz::TimeZone) -> String {
    // Every QCOW2 timestamp (u32 Unix seconds) fits in Jiff's range.
    jiff::Timestamp::from_second(i64::from(seconds))
        .expect("QCOW2 timestamp in range")
        .to_zoned(zone.clone())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn snapshot_age(seconds: u32, now: i64) -> String {
    let elapsed = now.saturating_sub(i64::from(seconds));
    match elapsed {
        ..=0 => "ahora".into(),
        1..=59 => format!("hace {elapsed} s"),
        60..=3599 => format!("hace {} min", elapsed / 60),
        3600..=86399 => format!("hace {} h", elapsed / 3600),
        86400..=172799 => "hace 1 día".into(),
        _ => format!("hace {} días", elapsed / 86400),
    }
}

#[test]
fn formats_snapshot_age() {
    assert_eq!(snapshot_age(100, 99), "ahora");
    assert_eq!(snapshot_age(0, 59), "hace 59 s");
    assert_eq!(snapshot_age(100, 220), "hace 2 min");
    assert_eq!(snapshot_age(0, 3600), "hace 1 h");
    assert_eq!(snapshot_age(0, 86400), "hace 1 día");
    assert_eq!(snapshot_age(0, 259200), "hace 3 días");
}

#[test]
fn formats_snapshot_creation_in_selected_timezone() {
    let santiago = jiff::tz::TimeZone::posix("<-04>4<-03>,M9.1.6/24,M4.1.6/24").unwrap();
    assert_eq!(
        snapshot_date(1_796_700_964, &santiago),
        "2026-12-08 00:36:04"
    );
    assert_eq!(
        snapshot_date(1_780_889_764, &santiago),
        "2026-06-07 23:36:04"
    );
    assert_eq!(
        snapshot_date(u32::MAX, &jiff::tz::TimeZone::UTC),
        "2106-02-07 06:28:15"
    );
}

fn draw_snapshot_panel(
    out: &mut impl Write,
    (x, y, width, height): (u16, u16, u16, u16),
    disk: &DiskSummary,
    selected: Option<usize>,
    unavailable_message: &str,
) -> io::Result<()> {
    let timezone = selected.map(|_| snapshot_timezone());
    let snapshots = disk.snapshots.as_ref();
    let mut title = match snapshots {
        Some(Ok(list)) => format!("Snapshots ({})", list.len()),
        _ => "Snapshots".into(),
    };
    if let Some((_, timezone_label)) = &timezone {
        title.push_str(" · ");
        title.push_str(timezone_label);
    }
    panel(out, x, y, width, height, &title, Color::DarkBlue)?;
    let inner_width = width - 4;
    let padding = u16::from(height >= 6);
    let content_y = y + 1 + padding;
    let content_rows = height - 2 - 2 * padding;
    let list = match snapshots {
        Some(Ok(list)) if !list.is_empty() => list,
        _ => {
            let message = match snapshots {
                Some(Ok(_)) => "Sin snapshots",
                Some(Err(error)) => error,
                None => unavailable_message,
            };
            for (row, line) in wrap_log(message, inner_width)
                .iter()
                .take(usize::from(content_rows))
                .enumerate()
            {
                label(
                    out,
                    x + 2,
                    content_y + row as u16,
                    inner_width,
                    line,
                    Color::Grey,
                )?;
            }
            return Ok(());
        }
    };
    let now = jiff::Timestamp::now().as_second();
    let time_width = if timezone.is_some() { 19 } else { 16 };
    let size_column_width = 14;
    let compact = inner_width < time_width + size_column_width + 12;
    let stride = if compact && content_rows >= 2 { 2 } else { 1 };
    let visible = usize::from(content_rows / stride);
    let selected = selected.map(|index| index.min(list.len() - 1));
    let first = selected.map_or(0, |index| (index + 1).saturating_sub(visible));
    for (index, snapshot) in list.iter().enumerate().skip(first).take(visible) {
        let active = selected == Some(index);
        let marker = if active { "›" } else { " " };
        let color = if active { Color::Yellow } else { Color::White };
        let time = match &timezone {
            Some((zone, _)) => snapshot_date(snapshot.date_sec, zone),
            None => snapshot_age(snapshot.date_sec, now),
        };
        let row = content_y + (index - first) as u16 * stride;
        let size = match disk.snapshot_sizes.get(index) {
            Some(Some(bytes)) => format!("≈{}", disk_size(Some(*bytes))),
            Some(None) => "—".into(),
            None => "…".into(),
        };
        let size_width = unicode_width::UnicodeWidthStr::width(size.as_str()) as u16;
        let size_offset = if compact {
            inner_width.saturating_sub(size_width)
        } else {
            inner_width - time_width - size_column_width
        };
        label(
            out,
            x + 2,
            row,
            size_offset.saturating_sub(2),
            &format!("{marker} {}", snapshot.name),
            color,
        )?;
        label(out, x + 2 + size_offset, row, size_width, &size, color)?;
        if stride == 2 {
            label(out, x + 4, row + 1, inner_width - 2, &time, Color::Grey)?;
        } else if !compact {
            label(
                out,
                x + 2 + inner_width - time_width,
                row,
                time_width,
                &time,
                Color::Grey,
            )?;
        }
    }
    Ok(())
}

fn draw_hardware_panels(
    out: &mut impl Write,
    guest: &guest::Guest,
    path: &Path,
    (x, y, width, height): (u16, u16, u16, u16),
    disk: &DiskSummary,
) -> io::Result<()> {
    let gap = u16::from(height >= 11) + u16::from(height >= 16);
    let available = height - gap;
    let hw_height = if available >= 13 {
        ((u32::from(available) * 3 / 5) as u16).max(9)
    } else {
        height
    };
    let padding = u16::from(hw_height >= 11);
    panel(
        out,
        x,
        y,
        width,
        hw_height,
        "\u{f2db} Hardware",
        Color::DarkBlue,
    )?;
    draw_hardware(
        out,
        guest,
        path,
        disk,
        x + 2,
        y + 1 + padding,
        width - 4,
        usize::from(hw_height - 2 - 2 * padding),
    )?;
    if hw_height < height {
        draw_snapshot_panel(
            out,
            (x, y + hw_height + gap, width, height - hw_height - gap),
            disk,
            None,
            SNAPSHOTS_UNAVAILABLE,
        )?;
    }
    Ok(())
}

fn draw(
    preferences: &Preferences,
    guests: &[&guest::Guest],
    disks: &[PathBuf],
    selected: usize,
    status: &str,
    sessions: &session::Sessions,
    disk: &DiskSummary,
    update_notice: Option<&str>,
) -> Result<()> {
    let (w, h) = terminal::size()?;
    let mut out = io::stdout().lock();
    queue!(out, Clear(ClearType::All))?;
    if h < 10 || w < 43 {
        draw_header(&mut out, w, "Amplía la terminal · q salir")?;
    } else {
        let split = (u32::from(w) * 2 / 5) as u16;
        let active = disks.get(selected).and_then(|path| sessions.get(path));
        let paused = sessions.values().filter(|m| m.paused()).count();
        let notice_on_second_row = draw_header_with_notice(
            &mut out,
            w,
            &format!(
                "KEMU  ◆  Inventario   {} VM   {RUNNING_ICON} {}   {PAUSED_ICON} {}   {OFF_ICON} {}",
                disks.len(),
                sessions.len() - paused,
                paused,
                disks
                    .iter()
                    .filter(|path| !sessions.contains_key(*path))
                    .count()
            ),
            update_notice,
        )?;
        if !notice_on_second_row {
            label(
                &mut out,
                0,
                1,
                w,
                installation_status(
                    active,
                    guests.get(selected).is_some_and(|g| g.name == "Windows"),
                ),
                Color::Yellow,
            )?;
        }
        let panel_top = BODY_TOP;
        let padding = u16::from(h >= 12);
        let content_top = panel_top + 1 + padding;
        let height = h - 5 - panel_top;
        panel(
            &mut out,
            0,
            panel_top,
            split,
            height,
            "\u{f108} Máquinas",
            Color::DarkCyan,
        )?;
        if active.is_some() || disks.is_empty() {
            panel(
                &mut out,
                split,
                panel_top,
                w - split,
                height,
                if active.is_some() {
                    "\u{f080} Recursos en vivo"
                } else {
                    "\u{f2db} Hardware"
                },
                Color::DarkBlue,
            )?;
        }
        let rows = usize::from(height - 2 - padding);
        let first = (selected + 1).saturating_sub(rows);
        for (i, path) in disks.iter().enumerate().skip(first).take(rows) {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            let alias = path
                .parent()
                .and_then(|dir| preferences.volumes.get(dir))
                .filter(|alias| !alias.is_empty());
            let display = match alias {
                Some(alias) => format!("{} {name} · {alias}", guests[i].icon),
                None => format!("{} {name}", guests[i].icon),
            };
            let (mark, color) = if i == selected {
                ("›", Color::Cyan)
            } else {
                (" ", Color::White)
            };
            let y = content_top + (i - first) as u16;
            let (icon, state_color) = machine_indicator(sessions.get(path));
            label(&mut out, 1, y, 1, mark, color)?;
            label(&mut out, 3, y, 1, icon, state_color)?;
            label(&mut out, 5, y, split - 6, &display, color)?;
        }
        if let Some(machine) = active {
            let x = split + 2;
            let width = w - split - 4;
            let metric_rows = rows.saturating_sub(1);
            let disk_rows = if metric_rows >= 9 && width >= 34 {
                4
            } else if metric_rows >= 5 {
                2
            } else {
                0
            };
            draw_ip(&mut out, machine, x, content_top, width)?;
            draw_metrics(
                &mut out,
                machine,
                x,
                content_top + 1,
                width,
                metric_rows - disk_rows,
                3,
            )?;
            let disk_y = content_top + (rows - disk_rows) as u16;
            match disk_rows {
                4 => draw_disk_usage(&mut out, disk, x, disk_y, width)?,
                2 => draw_disk_usage_bar(&mut out, disk, x, disk_y, width)?,
                _ => (),
            }
        } else if let Some(path) = disks.get(selected) {
            let gutter = u16::from(w >= 60);
            draw_hardware_panels(
                &mut out,
                guests[selected],
                path,
                (split + gutter, panel_top, w - split - gutter, height),
                disk,
            )?;
        } else {
            label(
                &mut out,
                3,
                content_top,
                split - 4,
                "Sin máquinas",
                Color::White,
            )?;
        }
        let actions = match active.map(|m| m.paused()) {
            Some(true) => {
                "[p Reanudar] [s Apagar] [r Reiniciar] [x Forzar apagado] [o Diagnóstico]"
            }
            Some(false) => "[p Pausar] [s Apagar] [r Reiniciar] [x Forzar apagado] [o Diagnóstico]",
            None if !disks.is_empty() => {
                "[g Encender] [b Con ISO] [e Editar] [d Eliminar] [o Diagnóstico]"
            }
            None => "",
        };
        let lines = wrap_log(actions, w);
        for (i, line) in lines.iter().take(2).enumerate() {
            label(&mut out, 0, h - 5 + i as u16, w, line, Color::Yellow)?;
        }
        label(&mut out, 0, h - 3, w, status, Color::Yellow)?;
        label(
            &mut out,
            0,
            h - 2,
            w,
            "↑↓ seleccionar   Enter detalles",
            Color::Cyan,
        )?;
        label(
            &mut out,
            0,
            h - 1,
            w,
            "i instalar  a QCOW2  c importar  v verificar  u volúmenes  t resultado",
            Color::Cyan,
        )?;
    }
    out.flush()?;
    Ok(())
}

type Button = (&'static str, &'static str);
fn buttons(paused: Option<bool>) -> Vec<Button> {
    let mut items = match paused {
        None => vec![
            ("Encender", "start"),
            ("Con ISO", "boot"),
            ("Exportar copia", "export"),
            ("Clonar", "clone"),
        ],
        Some(paused) => vec![
            (if paused { "Reanudar" } else { "Pausar" }, "pause"),
            ("Apagar", "shutdown"),
            ("Reiniciar", "reset"),
            ("Forzar apagado", "quit"),
        ],
    };
    items.extend([
        ("Almacenamiento", "storage"),
        ("Diagnóstico", "doctor"),
        ("Ver logs", "logs"),
        ("Volver", "back"),
    ]);
    items
}

fn panel(
    out: &mut impl Write,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    title: &str,
    color: Color,
) -> io::Result<()> {
    if width < 4 || height < 2 {
        return Ok(());
    }
    let inner = usize::from(width.saturating_sub(2));
    label(out, x, y, width, &format!("╭{}╮", "─".repeat(inner)), color)?;
    label(
        out,
        x + 2,
        y,
        width.saturating_sub(4),
        &format!(" {} ", title.trim()),
        color,
    )?;
    for row in y + 1..y + height - 1 {
        label(out, x, row, 1, "│", color)?;
        label(out, x + width - 1, row, 1, "│", color)?;
    }
    label(
        out,
        x,
        y + height - 1,
        width,
        &format!("╰{}╯", "─".repeat(inner)),
        color,
    )
}
fn wrap_log(line: &str, width: u16) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for ch in line.chars().filter(|c| !c.is_control()) {
        let columns = ch.width().unwrap_or(0);
        if used > 0 && used + columns > usize::from(width) {
            rows.push(String::new());
            used = 0;
        }
        rows.last_mut().unwrap().push(ch);
        used += columns;
    }
    rows
}

fn launch_error_summary(error: &str) -> &'static str {
    if error.starts_with("Disco vacío:") {
        return "Disco vacío. Usa Con ISO para instalar el sistema.";
    }
    if error.contains("Failed to get") && error.contains("lock") || error.contains("VM ocupada:") {
        "Disco en uso. Apaga la otra instancia de la VM. Pulsa l para ver Logs."
    } else {
        "QEMU no pudo iniciar. Pulsa o para diagnosticar o l para ver el registro."
    }
}

// Braille cells provide a 2 × 4 plotting grid per terminal character.
fn plot_line(samples: &[f64], width: usize, height: usize) -> Vec<String> {
    let mut cells = vec![vec![0; width]; height];
    let dots = [[1, 2, 4, 64], [8, 16, 32, 128]];
    let columns = width * 2;
    let samples = &samples[samples.len().saturating_sub(columns)..];
    let plotted_columns = if samples.len() > 1 {
        columns
    } else {
        samples.len()
    };
    let bottom = height * 4 - 1;
    let mut previous = None;
    for column in 0..plotted_columns {
        let position =
            column as f64 * (samples.len() - 1) as f64 / columns.saturating_sub(1).max(1) as f64;
        let left = position.floor() as usize;
        let right = (left + 1).min(samples.len() - 1);
        let value = samples[left] + (samples[right] - samples[left]) * position.fract();
        let row = bottom - (value * bottom as f64) as usize;
        let last = previous.replace(row).unwrap_or(row);
        for pixel in row.min(last)..=row.max(last) {
            cells[pixel / 4][column / 2] |= dots[column % 2][pixel % 4];
        }
    }
    cells
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|bits| {
                    if bits == 0 {
                        ' '
                    } else {
                        char::from_u32(0x2800 + bits).unwrap()
                    }
                })
                .collect()
        })
        .collect()
}

#[test]
fn plot_line_draws_flat_samples_without_filling_the_area() {
    assert_eq!(plot_line(&[0.; 4], 2, 2), ["  ", "⣀⣀"]);
    assert_eq!(plot_line(&[1.; 4], 2, 2), ["⠉⠉", "  "]);
    assert_eq!(plot_line(&[0.99; 4], 2, 2), ["⠒⠒", "  "]);
    assert_eq!(plot_line(&[0., 1.], 2, 2), [" ⣸", "⣰⠃"]);
    assert_eq!(plot_line(&[0.], 4, 2), ["    ", "⡀   "]);
    assert_eq!(plot_line(&[0.; 2], 4, 2), ["    ", "⣀⣀⣀⣀"]);
}

fn draw_plot(
    out: &mut impl Write,
    chart: &metrics::Chart,
    x: u16,
    y: u16,
    width: u16,
    height: usize,
) -> io::Result<()> {
    let plot_width = width.saturating_sub(2);
    if plot_width == 0 || height == 0 {
        return Ok(());
    }
    for (row, line) in plot_line(&chart.samples, usize::from(plot_width), height)
        .iter()
        .enumerate()
    {
        let y = y + row as u16;
        // Match both brackets to the dot rows used by the plot.
        let (left, right) = match (row == 0, row + 1 == height) {
            (true, true) => ("⣏", "⣹"),
            (true, false) => ("⡏", "⢹"),
            (false, true) => ("⣇", "⣸"),
            (false, false) => ("⡇", "⢸"),
        };
        label(out, x, y, 1, left, Color::White)?;
        label(out, x + 1, y, plot_width, line, Color::Cyan)?;
        label(out, x + width - 1, y, 1, right, Color::White)?;
    }
    Ok(())
}

fn draw_metric_card(
    out: &mut impl Write,
    chart: &metrics::Chart,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    value_width: u16,
) -> io::Result<()> {
    let title = format!("{} {}", chart.icon, chart.title);
    if height == 1 {
        label(out, x, y, width - value_width - 2, &title, Color::Grey)?;
        return label(
            out,
            x + width - value_width - 1,
            y,
            value_width + 1,
            &format!(
                "{:>size$}",
                chart.value,
                size = usize::from(value_width + 1)
            ),
            Color::White,
        );
    }

    let compact = height < 5;
    let header_width = if compact {
        width.saturating_sub(chart.value.len() as u16 + 6)
    } else {
        width - 5
    };
    let title: String = title.chars().take(usize::from(header_width)).collect();
    panel(out, x, y, width, height, &title, Color::DarkCyan)?;
    if compact {
        let current = format!(" {} ", chart.value);
        let current_width = (current.len() as u16).min(width - 2);
        label(
            out,
            x + width - current_width - 1,
            y,
            current_width,
            &current,
            Color::White,
        )?;
    }

    let plot_height = height - 2;
    let value_x = x + width - value_width - 2;
    draw_plot(
        out,
        chart,
        x + 2,
        y + 1,
        width - value_width - 5,
        usize::from(plot_height),
    )?;
    let scale = if plot_height == 1 {
        format!("0–{}", chart.scale)
    } else {
        chart.scale.clone()
    };
    let size = usize::from(value_width);
    label(
        out,
        value_x,
        y + 1,
        value_width,
        &format!("{scale:>size$}"),
        Color::Grey,
    )?;
    if !compact {
        label(
            out,
            value_x,
            y + 2,
            value_width,
            &format!("{:>size$}", chart.value),
            Color::White,
        )?;
    }
    if plot_height > 1 {
        label(
            out,
            value_x,
            y + plot_height,
            value_width,
            &format!("{:>size$}", "0"),
            Color::Grey,
        )?;
    }
    Ok(())
}

fn draw_metrics(
    out: &mut impl Write,
    machine: &session::Machine,
    x: u16,
    y: u16,
    width: u16,
    rows: usize,
    limit: usize,
) -> io::Result<()> {
    if rows == 0 {
        return Ok(());
    }
    let charts = machine.charts();
    let charts = &charts[..charts.len().min(limit)];
    let show_ips = limit > 3;
    let columns = if show_ips && width >= 64 { 2 } else { 1 };
    let disk_gap = usize::from(columns == 2 && charts.len() > 3);
    let chart_rows = (charts.len() + disk_gap).div_ceil(columns);
    let network_height = 5;
    let side_by_side = columns == 2 && charts.len() >= 3 && rows >= chart_rows * 3 + 2;
    let (y, rows) = if show_ips && !side_by_side {
        let height = rows.min(network_height);
        draw_network_card(out, machine, x, y, width, height)?;
        (y + height as u16, rows - height)
    } else {
        (y, rows)
    };
    if rows == 0 {
        return Ok(());
    }
    if charts.is_empty() {
        return label(out, x, y, width, "Midiendo recursos…", Color::DarkGrey);
    }
    let extra_network_rows = if !side_by_side || rows >= chart_rows * 5 {
        0
    } else if rows > chart_rows * 4 {
        1
    } else {
        2
    };
    let chart_space = rows - extra_network_rows;
    let (height, gap) = if chart_space + 1 >= chart_rows * 6 {
        (5, 1)
    } else if chart_space >= chart_rows * 5 {
        (5, 0)
    } else if chart_space >= chart_rows * 4 {
        (4, 0)
    } else if chart_space >= chart_rows * 3 {
        (3, 0)
    } else {
        (1, 0)
    };
    let network_extra = if side_by_side {
        network_height.saturating_sub(height)
    } else {
        0
    };
    let occupied = (height + gap) * chart_rows - gap + network_extra;
    let y = y + u16::from(rows > occupied);
    let column_gap = 4;
    let width = (width - (columns as u16 - 1) * column_gap) / columns as u16;
    if side_by_side {
        draw_network_card(
            out,
            machine,
            x + width + column_gap,
            y + (height + gap) as u16,
            width,
            height + network_extra,
        )?;
    }
    let value_width = charts
        .iter()
        .map(|chart| {
            chart
                .value
                .len()
                .max(chart.scale.len() + if height == 3 { 2 } else { 0 }) as u16
        })
        .max()
        .unwrap()
        .min(width - 7);
    for (i, chart) in charts.iter().enumerate() {
        let slot = if i >= 3 { i + disk_gap } else { i };
        let row = slot / columns * (height + gap) + if slot >= 4 { network_extra } else { 0 };
        if row + height > rows {
            break;
        }
        let x = x + (slot % columns) as u16 * (width + column_gap);
        draw_metric_card(
            out,
            chart,
            x,
            y + row as u16,
            width,
            height as u16,
            value_width,
        )?;
    }
    Ok(())
}

fn draw_ip(
    out: &mut impl Write,
    machine: &session::Machine,
    x: u16,
    y: u16,
    width: u16,
) -> io::Result<()> {
    let ips = machine
        .network()
        .ips
        .iter()
        .filter(|ip| ip.is_ipv4())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    label(
        out,
        x,
        y,
        width,
        &format!(
            "Red · IPv4: {}",
            if ips.is_empty() {
                "sin IP detectada"
            } else {
                &ips
            }
        ),
        Color::Cyan,
    )
}

fn draw_network_card(
    out: &mut impl Write,
    machine: &session::Machine,
    x: u16,
    y: u16,
    width: u16,
    height: usize,
) -> io::Result<()> {
    panel(
        out,
        x,
        y,
        width,
        height as u16,
        "\u{f0e8} Direcciones de red",
        Color::Cyan,
    )?;
    let network = machine.network();
    let inner_width = width - 4;
    let rows = height.saturating_sub(2);
    for (row, (family, ipv4)) in [("IPv4", true), ("IPv6", false)]
        .into_iter()
        .take(rows)
        .enumerate()
    {
        let addresses = network
            .ips
            .iter()
            .filter(|ip| ip.is_ipv4() == ipv4)
            .map(|ip| match network.prefixes.get(ip) {
                Some(prefix) if ipv4 && *prefix <= 32 => {
                    let host_bits = 32 - u32::from(*prefix);
                    let mask =
                        std::net::Ipv4Addr::from(u32::MAX.checked_shl(host_bits).unwrap_or(0));
                    format!("{ip} · máscara {mask}")
                }
                Some(prefix) => format!("{ip}/{prefix}"),
                None => ip.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let addresses = if addresses.is_empty() {
            "—"
        } else {
            &addresses
        };
        label(
            out,
            x + 2,
            y + 1 + row as u16,
            inner_width,
            &format!("{family:<4} · {addresses}"),
            Color::Cyan,
        )?;
    }
    if rows >= 3 {
        let mac = machine.network_mac();
        label(
            out,
            x + 2,
            y + 3,
            inner_width,
            &format!("{:<4} · {}", "MAC", mac.as_deref().unwrap_or("—")),
            Color::Cyan,
        )?;
    }
    Ok(())
}

fn draw_disk_usage(
    out: &mut impl Write,
    disk: &DiskSummary,
    x: u16,
    y: u16,
    width: u16,
) -> io::Result<()> {
    panel(
        out,
        x,
        y,
        width,
        4,
        "\u{f0a0} Disco · Ocupado en host",
        Color::DarkCyan,
    )?;
    draw_disk_usage_bar(out, disk, x + 2, y + 1, width - 4)
}

fn draw_disk_usage_bar(
    out: &mut impl Write,
    disk: &DiskSummary,
    x: u16,
    y: u16,
    width: u16,
) -> io::Result<()> {
    let values = match (disk.occupied, disk.capacity) {
        (Some(occupied), Some(capacity)) if capacity > 0 => {
            let ratio = occupied as f64 / capacity as f64;
            let filled = (f64::from(width) * ratio.min(1.0)).round() as u16;
            label(
                out,
                x,
                y,
                filled,
                &"█".repeat(usize::from(filled)),
                Color::Cyan,
            )?;
            let remaining = width - filled;
            label(
                out,
                x + filled,
                y,
                remaining,
                &"░".repeat(usize::from(remaining)),
                Color::DarkGrey,
            )?;
            let occupied = disk_size(Some(occupied));
            let capacity = disk_size(Some(capacity));
            if width >= 34 {
                format!("{occupied} / {capacity} · {:.1}%", ratio * 100.0)
            } else {
                format!("{occupied}/{capacity}")
            }
        }
        _ => "Uso no disponible".into(),
    };
    label(out, x, y + 1, width, &values, Color::Grey)
}

fn draw_charts(
    out: &mut impl Write,
    machine: &session::Machine,
    disk: &DiskSummary,
    w: u16,
    h: u16,
) -> io::Result<()> {
    panel(
        out,
        0,
        BODY_TOP,
        w,
        h - 8,
        "\u{f080} Recursos en vivo",
        Color::DarkBlue,
    )?;
    let rows = h - 10;
    let disk_rows = if rows >= 20 {
        5
    } else if rows >= 10 {
        4
    } else {
        0
    };
    let chart_rows = rows - disk_rows;
    draw_metrics(out, machine, 2, 3, w - 4, usize::from(chart_rows), 5)?;
    if disk_rows > 0 {
        draw_disk_usage(out, disk, 2, 3 + rows - 4, w - 4)?;
    }
    Ok(())
}

fn disk_size(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "—".into();
    };
    for (unit, scale) in [
        ("TiB", 1 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1 << 10),
    ] {
        if bytes >= scale {
            return format!("{:.2} {unit}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} B")
}

fn draw_hardware(
    out: &mut impl Write,
    guest: &guest::Guest,
    path: &Path,
    disk: &DiskSummary,
    x: u16,
    y: u16,
    width: u16,
    rows: usize,
) -> io::Result<()> {
    if rows == 0 {
        return Ok(());
    }
    let cfg = fs::File::open(path.with_extension("json"))
        .map_err(|error| error.to_string())
        .and_then(|file| {
            serde_json::from_reader::<_, serde_json::Value>(file).map_err(|error| error.to_string())
        });
    let cfg = match cfg {
        Ok(cfg) if cfg.is_object() => cfg,
        Ok(_) => return label(out, x, y, width, "Configuración inválida", Color::Yellow),
        Err(error) => {
            return label(
                out,
                x,
                y,
                width,
                &format!("Configuración: {error}"),
                Color::Yellow,
            );
        }
    };
    let ram = cfg["ram"].as_str().unwrap_or("2G");
    let ram = vm::ram_display(&vm::normalize_ram(ram).unwrap_or_else(|| ram.to_owned()));
    let cpu = match &cfg["cpu"] {
        serde_json::Value::Null => "2".into(),
        serde_json::Value::String(value) => value.to_owned(),
        value => value.to_string(),
    };
    let network = cfg["tipo_conexion"].as_str().unwrap_or("NAT");
    let fields = [
        (guest.icon, "Sistema", guest.name),
        (RAM_ICON, "RAM", ram.as_str()),
        ("\u{f2db}", "vCPU", cpu.as_str()),
        ("\u{f0e8}", "Red", network),
    ];
    let value_offset = if width >= 34 { 15 } else { 11 };
    let disk_row = fields.len();
    for (row, (icon, field, value)) in fields.into_iter().take(rows).enumerate() {
        label(
            out,
            x,
            y + row as u16,
            value_offset - 1,
            &format!("{icon} {field}"),
            Color::Grey,
        )?;
        label(
            out,
            x + value_offset,
            y + row as u16,
            width - value_offset,
            value,
            Color::White,
        )?;
    }

    if disk_row < rows {
        let y = y + disk_row as u16;
        label(out, x, y, width, "\u{f0a0} Disco", Color::Grey)?;
        let remaining = rows - disk_row - 1;
        let chart_rows = if remaining >= 5 && width >= 34 {
            4
        } else if remaining >= 2 {
            2
        } else {
            0
        };
        let path_rows = remaining - chart_rows;
        if path_rows == 0 {
            let file_name = path.file_name().unwrap_or_default().to_string_lossy();
            label(
                out,
                x + value_offset,
                y,
                width - value_offset,
                &file_name,
                Color::White,
            )?;
        } else {
            for (row, line) in wrap_log(&path.to_string_lossy(), width - 2)
                .into_iter()
                .take(path_rows)
                .enumerate()
            {
                label(
                    out,
                    x + 2,
                    y + 1 + row as u16,
                    width - 2,
                    &line,
                    Color::White,
                )?;
            }
        }
        let chart_y = y + 1 + path_rows as u16;
        match chart_rows {
            4 => draw_disk_usage(out, disk, x, chart_y, width)?,
            2 => draw_disk_usage_bar(out, disk, x, chart_y, width)?,
            _ => (),
        }
    }
    Ok(())
}

fn port_panel_layout(height: u16) -> ([u16; 3], u16) {
    let gap = u16::from(height >= 13);
    let content = height.saturating_sub(6 + 2 * gap).max(3);
    let listeners = content / 2;
    let nat = (content - listeners) / 2;
    ([listeners, nat, content - listeners - nat], gap)
}

const SNAPSHOT_BUTTONS: [Button; 4] = [
    ("Crear", "snapshot-create"),
    ("Restaurar", "snapshot-restore"),
    ("Eliminar", "snapshot-delete"),
    ("Actualizar", "refresh"),
];

#[derive(Clone, Copy, Default)]
struct SnapshotSelection {
    index: usize,
    button: usize,
}

fn snapshot_buttons(can_manage: bool, has_snapshots: bool) -> [bool; 4] {
    let can_modify_existing = can_manage && has_snapshots;
    [can_manage, can_modify_existing, can_modify_existing, true]
}

fn clipboard_tool(program: &str, args: &[&str], text: &str, stdout: Stdio) -> io::Result<Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().unwrap().write_all(text.as_bytes());
    let output = child.wait_with_output()?;
    written?;
    Ok(output)
}

fn copy_agent_command(text: &str) -> io::Result<&'static str> {
    let copy = |program, args: &[&str]| {
        clipboard_tool(program, args, text, Stdio::null())
            .is_ok_and(|output| output.status.success())
    };
    #[cfg(windows)]
    let copied = copy("clip.exe", &[]);
    #[cfg(unix)]
    let copied = (env::var_os("WAYLAND_DISPLAY").is_some() && copy("wl-copy", &[]))
        || (env::var_os("DISPLAY").is_some()
            && (copy("xclip", &["-selection", "clipboard"])
                || copy("xsel", &["--clipboard", "--input"])))
        || (cfg!(target_os = "macos") && copy("pbcopy", &[]));
    if copied {
        return Ok("Comando copiado al portapapeles.");
    }
    let encoded = clipboard_tool("base64", &[], text, Stdio::piped())?;
    if !encoded.status.success() {
        return Err(io::Error::other(
            "No se pudo preparar el texto para copiar.",
        ));
    }
    let encoded: String = String::from_utf8_lossy(&encoded.stdout).lines().collect();
    let mut out = io::stdout().lock();
    write!(out, "\x1b]52;c;{encoded}\x1b\\")?;
    out.flush()?;
    Ok("Comando enviado al portapapeles de la terminal.")
}

#[derive(Default)]
struct UsbTab {
    index: usize,
    button: usize,
    drives: Vec<usb::Drive>,
    error: Option<String>,
    scan: Option<mpsc::Receiver<io::Result<Vec<usb::Drive>>>>,
    checked: Option<Instant>,
}

impl UsbTab {
    fn refresh(&mut self) {
        if let Some(scan) = &self.scan {
            match scan.try_recv() {
                Ok(Ok(drives)) => {
                    self.drives = drives;
                    self.error = None;
                }
                Ok(Err(error)) => {
                    self.drives.clear();
                    self.error = Some(error.to_string());
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.drives.clear();
                    self.error = Some("No se pudo consultar el inventario USB".into());
                }
            }
            self.scan = None;
        }
        if self
            .checked
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(3))
        {
            let (sender, receiver) = mpsc::channel();
            thread::spawn(move || {
                let _ = sender.send(usb::scan());
            });
            self.checked = Some(Instant::now());
            self.scan = Some(receiver);
        }
    }

    fn rows<'a>(
        &'a self,
        machine: Option<&'a session::Machine>,
    ) -> Vec<(&'a usb::Drive, Option<&'a usb::Attached>)> {
        let attached = machine.and_then(session::Machine::usb).unwrap_or_default();
        attached
            .iter()
            .map(|entry| (&entry.drive, Some(entry)))
            .chain(
                self.drives
                    .iter()
                    .filter(|drive| !attached.iter().any(|entry| entry.drive.key == drive.key))
                    .map(|drive| (drive, None)),
            )
            .collect()
    }

    fn selected<'a>(
        &'a self,
        rows: &[(&'a usb::Drive, Option<&'a usb::Attached>)],
    ) -> Option<(&'a usb::Drive, Option<&'a usb::Attached>)> {
        rows.get(self.index.min(rows.len().saturating_sub(1)))
            .copied()
    }
}

fn draw_usb(
    out: &mut impl Write,
    w: u16,
    h: u16,
    tab: &UsbTab,
    machine: Option<&session::Machine>,
) -> Result<()> {
    let height = h - 8;
    panel(out, 0, BODY_TOP, w, height, "Unidades USB", Color::DarkBlue)?;
    let rows = tab.rows(machine);
    let selected = tab.index.min(rows.len().saturating_sub(1));
    let capacity = usize::from(height - 2);
    let start = (selected + 1).saturating_sub(capacity);
    for (i, (drive, attached)) in rows.iter().enumerate().skip(start).take(capacity) {
        let state = match attached {
            Some(entry) if entry.removing => "Retirando…",
            Some(_) => "Conectado",
            None if drive.blocked.is_some() => "Ocupado",
            None if drive.mounted_on_host() => "Montado",
            None => "Disponible",
        };
        let mark = if i == selected { "›" } else { " " };
        label(
            out,
            2,
            BODY_TOP + 1 + (i - start) as u16,
            w - 4,
            &format!(
                "{mark} {} · {} · {state}",
                drive.name,
                disk_size(Some(drive.size))
            ),
            if i == selected {
                Color::Cyan
            } else {
                Color::White
            },
        )?;
    }
    if rows.is_empty() {
        let empty = if tab.scan.is_some() {
            "Buscando unidades USB…"
        } else {
            "Sin unidades USB detectadas"
        };
        label(
            out,
            2,
            BODY_TOP + 1,
            w - 4,
            tab.error.as_deref().unwrap_or(empty),
            Color::Grey,
        )?;
    }
    panel(out, 0, h - 6, w, 4, "Acciones", Color::DarkCyan)?;
    let active = machine.and_then(session::Machine::usb).is_some();
    let current = tab.selected(&rows);
    let controls = [
        (
            "Conectar",
            active && current.is_some_and(|(d, a)| a.is_none() && d.blocked.is_none()),
        ),
        (
            "Desconectar",
            active && current.is_some_and(|(_, a)| a.is_some_and(|a| !a.removing)),
        ),
        ("Actualizar", true),
    ];
    let columns = if w >= 48 { 3 } else { 2 };
    let width = (w - 4) / columns;
    for (i, (name, enabled)) in controls.into_iter().enumerate() {
        let color = if !enabled {
            Color::DarkGrey
        } else if tab.button == i {
            Color::Yellow
        } else {
            Color::Cyan
        };
        label(
            out,
            2 + width * (i as u16 % columns),
            h - 5 + i as u16 / columns,
            width,
            &format!("[{name}]"),
            color,
        )?;
    }
    let hint = match (machine, current) {
        (None, _) => "Inicia la VM para conectar una unidad USB.",
        (Some(machine), _) if machine.usb().is_none() => {
            "Vuelve a iniciar la VM para habilitar USB."
        }
        (_, Some((_, Some(entry)))) if entry.removing => "Esperando a que QEMU libere la unidad.",
        (_, Some((_, Some(_)))) => "Expulsa la unidad en el invitado antes de desconectarla.",
        (_, Some((drive, None))) => drive.blocked.as_deref().unwrap_or_else(|| {
            if drive.mounted_on_host() {
                "Conectar desmontará la unidad del anfitrión."
            } else {
                ""
            }
        }),
        _ => "",
    };
    let hint_x = if columns == 2 { 2 + width } else { 2 };
    label(out, hint_x, h - 4, w - hint_x - 2, hint, Color::Grey)?;
    Ok(())
}

fn details(
    guest: &guest::Guest,
    path: &Path,
    machine: Option<&session::Machine>,
    button: usize,
    ports: Option<usize>,
    port_scroll: &mut usize,
    snapshot_selection: Option<SnapshotSelection>,
    usb: Option<&UsbTab>,
    snapshots_supported: bool,
    disk: &DiskSummary,
    log_offset: Option<usize>,
    history: &[String],
    status: &str,
) -> Result<()> {
    let snapshots = disk.snapshots.as_ref();
    let logs = log_offset.is_some();
    let (w, h) = terminal::size()?;
    let mut out = io::stdout().lock();
    queue!(out, Clear(ClearType::All))?;
    if w < 36 || h < if ports.is_some() && !logs { 17 } else { 13 } {
        draw_header(&mut out, w, "Amplía la terminal · Esc volver")?;
        out.flush()?;
        return Ok(());
    }
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let (icon, state_color) = machine_indicator(machine);
    let title = format!("  KEMU  ◆  {} {name} · {}", guest.icon, guest.name);
    let tabs = if logs {
        "Logs"
    } else if usb.is_some() {
        "1 Recursos  2 Puertos  3 Snapshots  [4 USB]"
    } else if snapshot_selection.is_some() {
        "1 Recursos  2 Puertos  [3 Snapshots]  4 USB"
    } else if ports.is_some() {
        "1 Recursos  [2 Puertos]  3 Snapshots  4 USB"
    } else {
        "[1 Recursos]  2 Puertos  3 Snapshots  4 USB"
    };
    let tabs = if !logs && w < 43 {
        if usb.is_some() {
            "1 Rec  2 Puertos  3 Snap  [4 USB]"
        } else if snapshot_selection.is_some() {
            "1 Rec  2 Puertos  [3 Snap]  4 USB"
        } else if ports.is_some() {
            "1 Rec  [2 Puertos]  3 Snap  4 USB"
        } else {
            "[1 Rec]  2 Puertos  3 Snap  4 USB"
        }
    } else {
        tabs
    };
    let tab_width = tabs.len() as u16;
    let tab_x = (w - tab_width) / 2;
    let tab_y = 1;
    draw_header(&mut out, w, &title)?;
    label(&mut out, 0, 0, 1, icon, state_color)?;
    label(&mut out, tab_x, tab_y, tab_width, tabs, Color::Cyan)?;
    if !logs && !snapshots_supported {
        let disabled_tab = if w < 43 { "3 Snap" } else { "3 Snapshots" };
        let width = disabled_tab.len() as u16;
        label(
            &mut out,
            tab_x + tabs.find(disabled_tab).unwrap_or_default() as u16,
            tab_y,
            width,
            disabled_tab,
            Color::DarkGrey,
        )?;
    }
    let body_height = if logs { h - 4 } else { h - 8 };
    let rows = usize::from(body_height - 2);
    if logs {
        panel(
            &mut out,
            0,
            BODY_TOP,
            w,
            body_height,
            "Logs de QEMU",
            Color::DarkBlue,
        )?;
    }
    if logs {
        let mut v = if let Some(machine) = machine {
            machine.logs()
        } else if !history.is_empty() {
            history.to_vec()
        } else {
            match session::saved_logs(path) {
                Ok(lines) => lines,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => vec![format!("No se pudo leer el registro guardado: {e}")],
            }
        };
        if v.is_empty() {
            v.push(
                if machine.is_some() {
                    "QEMU activo · esperando mensajes del monitor"
                } else {
                    "VM apagada · sin registro guardado. El próximo arranque quedará registrado."
                }
                .into(),
            );
        }
        let wrapped: Vec<_> = v.iter().flat_map(|line| wrap_log(line, w - 4)).collect();
        let offset = log_offset
            .unwrap_or_default()
            .min(wrapped.len().saturating_sub(rows));
        let end = wrapped.len() - offset;
        let start = end.saturating_sub(rows);
        for (i, line) in wrapped[start..end].iter().enumerate() {
            label(&mut out, 2, 3 + i as u16, w - 4, line, Color::White)?;
        }
    } else if let Some(usb) = usb {
        draw_usb(&mut out, w, h, usb, machine)?;
    } else if let Some(selection) = snapshot_selection {
        draw_snapshot_panel(
            &mut out,
            (0, BODY_TOP, w, body_height),
            disk,
            Some(selection.index),
            "Apaga la VM para consultar el disco.",
        )?;
    } else if let Some(offset) = ports {
        let listeners = machine.and_then(|m| m.network().ports.as_ref());
        let title = listeners.map_or_else(
            || "Puertos TCP en escucha".to_owned(),
            |list| format!("Puertos TCP en escucha · {}", list.len()),
        );
        let (panel_rows, gap) = port_panel_layout(body_height);
        let network = machine.map(|m| m.network());
        let list = listeners.map(Vec::as_slice).unwrap_or_default();
        let selected = offset.min(list.len().saturating_sub(1));
        let visible = (usize::from(panel_rows[0]) / 2).max(1);
        let first = (selected + 1).saturating_sub(visible);
        let mut lines = Vec::new();
        if list.is_empty() {
            let message = if machine.is_none() {
                "Máquina apagada"
            } else if listeners.is_none() {
                "Sin datos del agente invitado"
            } else {
                "Sin puertos TCP en escucha"
            };
            lines.push((Color::Grey, message.into()));
            if machine.is_some() {
                if panel_rows[0] >= 5 {
                    lines.push((Color::Reset, String::new()));
                }
                lines.push((Color::Cyan, AGENT_INSTALL_HELP.into()));
                lines.extend(
                    guest
                        .agent_install_steps()
                        .map(|step| (Color::White, format!("  {step}"))),
                );
                if guest.agent_install_command().is_some() {
                    lines.push((Color::Cyan, format!("  {COPY_AGENT_BUTTON}")));
                }
            }
        } else {
            if panel_rows[0] >= 4 {
                lines.push((
                    Color::Grey,
                    "  PUERTO   SERVICIO   DIRECCIÓN DE ESCUCHA".into(),
                ));
            }
            for (index, port) in list.iter().enumerate().skip(first).take(visible) {
                let service = match port {
                    22 => "SSH",
                    25 => "SMTP",
                    53 => "DNS",
                    80 => "HTTP",
                    443 => "HTTPS",
                    445 => "SMB",
                    3389 => "RDP",
                    5355 => "LLMNR",
                    _ => "—",
                };
                let addresses = network
                    .into_iter()
                    .flat_map(|n| &n.listeners)
                    .filter(|l| l.port == *port)
                    .map(|l| l.address.as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", ");
                let mark = if index == selected { "›" } else { " " };
                lines.push((
                    if index == selected {
                        Color::Cyan
                    } else {
                        Color::White
                    },
                    format!(
                        "{mark} {port:>5}   {service:<8}   {}",
                        if addresses.is_empty() {
                            "—"
                        } else {
                            &addresses
                        }
                    ),
                ));
            }
            if lines.len() + 3 <= usize::from(panel_rows[0]) {
                lines.push((Color::Reset, String::new()));
            }
            let detail_title = format!("── Proceso · TCP {} ", list[selected]);
            let divider_width = usize::from(w - 4).saturating_sub(detail_title.chars().count());
            lines.push((
                Color::DarkCyan,
                format!("{detail_title}{}", "─".repeat(divider_width)),
            ));
            let mut found = false;
            for listener in network
                .into_iter()
                .flat_map(|n| &n.listeners)
                .filter(|l| l.port == list[selected])
            {
                found = true;
                let pid = listener
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "—".into());
                lines.push((
                    Color::White,
                    format!(
                        "  {} · {} · PID {pid} · usuario {}",
                        listener.address,
                        listener.process.as_deref().unwrap_or("—"),
                        listener.user.as_deref().unwrap_or("—")
                    ),
                ));
            }
            if !found {
                lines.push((Color::Grey, "  Sin datos del proceso".into()));
            }
        }
        let mut nat_lines = Vec::new();
        let saved_rules = if machine.is_none() {
            vm::read_config(&path.with_extension("json"))
                .ok()
                .filter(vm::uses_nat)
                .and_then(|cfg| vm::nat_rules(&cfg).ok())
                .map(|rules| rules.iter().map(ToString::to_string).collect::<Vec<_>>())
        } else {
            None
        };
        match network
            .and_then(|n| n.nat_rules.as_ref())
            .or(saved_rules.as_ref())
        {
            Some(rules) if !rules.is_empty() => {
                nat_lines.extend(rules.iter().map(|s| (Color::White, s.clone())));
            }
            Some(_) => nat_lines.push((Color::Grey, "Sin reenvíos configurados".into())),
            None => nat_lines.push((Color::Grey, "Sin información de reenvíos NAT".into())),
        }

        let events = match network.filter(|n| !n.events.is_empty()) {
            Some(n) => n.events.iter().map(|s| (Color::White, s.clone())).collect(),
            None => vec![(Color::Grey, "Sin cambios registrados".into())],
        };
        let sections = [
            (title.as_str(), lines),
            ("Reenvíos NAT · TCP/UDP", nat_lines),
            ("Cambios recientes", events),
        ]
        .map(|(title, lines)| {
            let wrapped: Vec<_> = lines
                .into_iter()
                .flat_map(|(color, text)| {
                    wrap_log(&text, w - 4)
                        .into_iter()
                        .map(move |line| (color, line))
                })
                .collect();
            (title, wrapped)
        });
        let max_scroll = sections
            .iter()
            .zip(panel_rows)
            .map(|((_, lines), rows)| lines.len().saturating_sub(usize::from(rows)))
            .max()
            .unwrap_or_default();
        *port_scroll = (*port_scroll).min(max_scroll);

        let mut y = BODY_TOP;
        for ((title, lines), rows) in sections.iter().zip(panel_rows) {
            let rows_usize = usize::from(rows);
            let start = (*port_scroll).min(lines.len().saturating_sub(rows_usize));
            panel(&mut out, 0, y, w, rows + 2, title, Color::DarkBlue)?;
            for (i, (color, line)) in lines.iter().skip(start).take(rows_usize).enumerate() {
                label(&mut out, 2, y + 1 + i as u16, w - 4, line, *color)?;
            }
            y += rows + 2 + gap;
        }
    } else if let Some(m) = machine {
        draw_charts(&mut out, m, disk, w, h)?;
    } else {
        draw_hardware_panels(&mut out, guest, path, (0, BODY_TOP, w, body_height), disk)?;
    }
    if let Some(selection) = snapshot_selection.filter(|_| !logs) {
        panel(&mut out, 0, h - 6, w, 4, "Acciones", Color::DarkCyan)?;
        let has_snapshots = matches!(snapshots, Some(Ok(list)) if !list.is_empty());
        let enabled = snapshot_buttons(machine.is_none(), has_snapshots);
        let columns = if w >= 68 { 4 } else { 2 };
        let width = (w - 4) / columns;
        for (i, ((title, _), enabled)) in SNAPSHOT_BUTTONS.iter().zip(enabled).enumerate() {
            let i_col = i as u16;
            label(
                &mut out,
                2 + (i_col % columns) * width,
                h - 5 + i_col / columns,
                width,
                &format!("[{title}]"),
                if !enabled {
                    Color::DarkGrey
                } else if selection.button == i {
                    Color::Yellow
                } else {
                    Color::Cyan
                },
            )?;
        }
    } else if !logs && usb.is_none() {
        panel(&mut out, 0, h - 6, w, 4, "Acciones", Color::DarkCyan)?;
        for (i, (title, _)) in buttons(machine.map(|m| m.paused())).iter().enumerate() {
            let col = (w - 4) / 4;
            label(
                &mut out,
                2 + (i % 4) as u16 * col,
                h.saturating_sub(5) + (i / 4) as u16,
                col,
                &format!("[{title}]"),
                if i == button {
                    Color::Yellow
                } else {
                    Color::Cyan
                },
            )?;
        }
    }
    let notice = if snapshot_selection.is_some() && !logs && machine.is_some() {
        "Apaga la VM para gestionar los snapshots."
    } else if status.is_empty() && usb.is_none() {
        installation_status(machine, guest.name == "Windows")
    } else {
        status
    };
    label(&mut out, 0, h - 2, w, notice, Color::Yellow)?;
    label(
        &mut out,
        0,
        h.saturating_sub(1),
        w,
        if logs {
            "↑ ↓ desplazar   Esc volver"
        } else if usb.is_some() {
            "↑↓ unidad   ← → Tab acción   Enter activar   Esc volver"
        } else if snapshot_selection.is_some() {
            "↑↓ snapshot   ← → Tab seleccionar acción   Enter activar   Esc volver"
        } else if ports.is_some() {
            "n editor NAT   ↑↓ puerto   RePág/AvPág desplazar   Esc volver"
        } else {
            "← → Tab seleccionar   Enter activar   h historial   o diagnóstico   l logs   t resultado   Esc volver"
        },
        Color::Cyan,
    )?;
    out.flush()?;
    Ok(())
}

struct CopyJob {
    label: String,
    bytes: backup::Counter,
    handle: Option<thread::JoinHandle<(String, Option<PathBuf>)>>,
}
impl CopyJob {
    fn restore(bundle: PathBuf, volume: PathBuf) -> Self {
        Self::start(
            format!("Importar copia {} → {}", bundle.display(), volume.display()),
            move || {
                let disk = backup::restore(&bundle, &volume)?;
                Ok((
                    format!("Copia restaurada en {}", disk.display()),
                    Some(disk),
                ))
            },
        )
    }
    fn start(
        label: String,
        work: impl FnOnce() -> Result<(String, Option<PathBuf>)> + Send + 'static,
    ) -> Self {
        let bytes = backup::Counter::default();
        let counter = bytes.clone();
        let handle = thread::spawn(move || {
            backup::track_transfer(counter);
            work().unwrap_or_else(|e| (format!("Error: {e}"), None))
        });
        Self {
            label,
            bytes,
            handle: Some(handle),
        }
    }
}
impl Drop for CopyJob {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(super) fn run(home: &Path, config: &Path, p: &mut Preferences) -> Result<()> {
    if !io::stdout().is_terminal() {
        return Err("Abre una terminal interactiva o ejecuta kemu help.".into());
    }
    let (update_tx, update_rx) = mpsc::channel();
    thread::spawn(move || {
        if let Ok(Some(update)) = update::available() {
            let _ = update_tx.send(format!(
                "Actualización {} disponible · ejecuta kemu update",
                update.tag
            ));
        }
    });
    let mut update_notice = None;
    let mut job: Option<CopyJob> = None;
    let mut last_report = String::new();
    let mut last_disk = None;
    let mut sessions = session::Sessions::new();
    let mut detail = None::<PathBuf>;
    let mut ports = None::<usize>;
    let mut port_scroll = 0;
    let mut snapshot_selection = None;
    let mut usb_tab = None::<UsbTab>;
    let mut usb_request = None;
    let mut logs = false;
    let mut log_offset: usize = 0;
    let mut button = 0usize;
    let mut archive = BTreeMap::<PathBuf, Vec<String>>::new();
    let mut selected = 0usize;
    let mut status = String::new();
    loop {
        let disks = vm::inventory(home, p)?;
        let (guests, snapshot_support): (Vec<_>, Vec<_>) = disks
            .iter()
            .map(|path| {
                let cfg = fs::File::open(path.with_extension("json"))
                    .ok()
                    .and_then(|file| serde_json::from_reader(file).ok())
                    .unwrap_or_default();
                let supports_snapshots = vm::hardware_config(&cfg)
                    .is_ok_and(|hardware| hardware.supports_disk_snapshots());
                (guest::configured(&cfg, path), supports_snapshots)
            })
            .unzip();
        selected = detail
            .as_ref()
            .and_then(|path| disks.iter().position(|disk| disk == path))
            .unwrap_or_else(|| selected.min(disks.len().saturating_sub(1)));
        let screen = Screen::enter()?;
        let mut disk_cache = BTreeMap::<PathBuf, (bool, DiskSummary)>::new();
        let mut measurement: Option<SnapshotMeasurement> = None;
        let empty_disk = DiskSummary::default();
        let action = loop {
            if job
                .as_ref()
                .is_some_and(|j| j.handle.as_ref().unwrap().is_finished())
            {
                let mut finished = job.take().unwrap();
                (last_report, last_disk) = finished
                    .handle
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or_else(|_| ("Error interno en la operación".into(), None));
                status = last_report
                    .lines()
                    .next()
                    .unwrap_or("Finalizado")
                    .to_owned();
                break "job-finished";
            }
            sessions.retain(|path, m| {
                if m.finished() {
                    archive.insert(
                        path.clone(),
                        session::saved_logs(path).unwrap_or_else(|_| m.logs()),
                    );
                    if disks.get(selected) == Some(path) {
                        status = "Máquina apagada.".into();
                    }
                    if detail.as_ref() == Some(path) {
                        // Active button indices refer to different actions after shutdown.
                        button = buttons(None).len() - 1;
                    }
                    false
                } else {
                    true
                }
            });
            for path in &disks {
                if !sessions.contains_key(path)
                    && let Some(machine) = session::Machine::connect(path)
                {
                    sessions.insert(path.clone(), machine);
                }
            }
            let snapshots_supported = snapshot_support.get(selected).copied().unwrap_or_default();
            if !snapshots_supported {
                snapshot_selection = None;
            }
            let selected_disk = detail
                .as_ref()
                .or_else(|| disks.get(selected))
                .map(|path| (path, sessions.contains_key(path)));
            if let Some(pending) = &measurement {
                let result = match pending.result.try_recv() {
                    Ok(bytes) => Some(bytes),
                    Err(mpsc::TryRecvError::Disconnected) => Some(None),
                    Err(mpsc::TryRecvError::Empty) => None,
                };
                if let Some(bytes) = result {
                    if let Some((_, disk)) = disk_cache.get_mut(&pending.path)
                        && disk.next_snapshot() == Some(&pending.snapshot)
                    {
                        disk.snapshot_sizes.push(bytes);
                    }
                    measurement = None;
                }
            }
            let job_status = job.as_ref().map(|j| {
                format!(
                    "{} MiB procesados · {}",
                    j.bytes.load(std::sync::atomic::Ordering::Relaxed) / (1 << 20),
                    j.label
                )
            });
            let display_status = job_status.as_deref().unwrap_or(&status);
            let disk: &DiskSummary = if let Some((path, running)) = selected_disk {
                let (was_running, disk) = disk_cache.entry(path.clone()).or_insert_with(|| {
                    (
                        running,
                        DiskSummary::read(path, running, snapshots_supported),
                    )
                });
                if *was_running != running {
                    let mut fresh = DiskSummary::read(path, running, snapshots_supported);
                    if disk.snapshots == fresh.snapshots {
                        fresh.snapshot_sizes = std::mem::take(&mut disk.snapshot_sizes);
                    }
                    *disk = fresh;
                    *was_running = running;
                }
                if running
                    && (detail.is_none()
                        || (!logs && ports.is_none() && snapshot_selection.is_none()))
                {
                    disk.refresh_live_usage(path);
                }
                if measurement.is_none()
                    && let Some(snapshot) = disk.next_snapshot()
                {
                    measurement = Some(SnapshotMeasurement::start(path, snapshot));
                }
                disk
            } else {
                &empty_disk
            };
            let snapshots = disk.snapshots.as_ref();
            if let Some(path) = detail.as_ref() {
                if let Some(i) = disks.iter().position(|p| p == path) {
                    button = button.min(buttons(sessions.get(path).map(|m| m.paused())).len() - 1);
                    if let Some(tab) = &mut usb_tab {
                        tab.refresh();
                    }
                    details(
                        guests[i],
                        path,
                        sessions.get(path),
                        button,
                        ports,
                        &mut port_scroll,
                        snapshot_selection,
                        usb_tab.as_ref(),
                        snapshots_supported,
                        disk,
                        logs.then_some(log_offset),
                        archive.get(path).map(Vec::as_slice).unwrap_or_default(),
                        display_status,
                    )?;
                } else {
                    detail = None;
                    continue;
                }
            } else {
                if let Ok(notice) = update_rx.try_recv() {
                    update_notice = Some(notice);
                }
                draw(
                    p,
                    &guests,
                    &disks,
                    selected,
                    display_status,
                    &sessions,
                    disk,
                    update_notice.as_deref(),
                )?;
            }
            let refresh = if disk.next_snapshot().is_some() {
                Duration::from_millis(150)
            } else {
                HOST_REFRESH
            };
            if !event::poll(refresh)? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if key.code == KeyCode::Enter
                && (key.kind == KeyEventKind::Repeat
                    || disks
                        .get(selected)
                        .and_then(|path| sessions.get_mut(path))
                        .is_some_and(session::Machine::finished))
            {
                continue;
            }
            let machine = disks.get(selected).and_then(|path| sessions.get(path));
            if key.code == KeyCode::Char('t') && !last_report.is_empty() {
                break "report";
            }
            if detail.is_some() {
                let actions = buttons(machine.map(|m| m.paused()));
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if logs {
                            logs = false;
                        } else {
                            detail = None;
                        }
                        continue;
                    }
                    KeyCode::Char('h') => break "history",
                    KeyCode::Char('o') => break "doctor",
                    KeyCode::Char('l') => {
                        logs = !logs;
                        log_offset = 0;
                        continue;
                    }
                    KeyCode::Up if logs => {
                        log_offset = log_offset.saturating_add(1);
                        continue;
                    }
                    KeyCode::Down if logs => {
                        log_offset = log_offset.saturating_sub(1);
                        continue;
                    }
                    KeyCode::End if logs => {
                        log_offset = 0;
                        continue;
                    }
                    _ if logs => continue,
                    KeyCode::Char('1') => {
                        usb_tab = None;
                        snapshot_selection = None;
                        ports = None;
                        continue;
                    }
                    KeyCode::Char('2') => {
                        usb_tab = None;
                        snapshot_selection = None;
                        ports = Some(0);
                        port_scroll = 0;
                        continue;
                    }
                    KeyCode::Char('3') => {
                        usb_tab = None;
                        if snapshots_supported {
                            ports = None;
                            snapshot_selection = Some(SnapshotSelection {
                                index: 0,
                                button: if machine.is_none() { 0 } else { 3 },
                            });
                        }
                        continue;
                    }
                    KeyCode::Char('4') => {
                        snapshot_selection = None;
                        ports = None;
                        usb_tab.get_or_insert_with(UsbTab::default);
                        status.clear();
                        continue;
                    }
                    _ if usb_tab.is_some() => {
                        let tab = usb_tab.as_mut().unwrap();
                        let rows = tab.rows(machine);
                        let index = tab.index.min(rows.len().saturating_sub(1));
                        match key.code {
                            KeyCode::Up => tab.index = index.saturating_sub(1),
                            KeyCode::Down => {
                                tab.index = (index + 1).min(rows.len().saturating_sub(1))
                            }
                            KeyCode::Tab | KeyCode::Right => tab.button = (tab.button + 1) % 3,
                            KeyCode::BackTab | KeyCode::Left => tab.button = (tab.button + 2) % 3,
                            KeyCode::F(5) => tab.checked = None,
                            KeyCode::Enter if tab.button == 2 => tab.checked = None,
                            KeyCode::Enter if machine.and_then(session::Machine::usb).is_some() => {
                                if let Some((drive, attached)) = tab.selected(&rows) {
                                    usb_request = match (tab.button, attached) {
                                        (0, None) if drive.blocked.is_none() => Some((
                                            drive.name.clone(),
                                            session::UsbControl::Attach {
                                                key: drive.key.clone(),
                                                allow_unmount: drive.mounted_on_host(),
                                            },
                                        )),
                                        (1, Some(entry)) if !entry.removing => Some((
                                            drive.name.clone(),
                                            session::UsbControl::Detach(entry.id.clone()),
                                        )),
                                        _ => None,
                                    };
                                    if usb_request.is_some() {
                                        break "usb";
                                    }
                                }
                            }
                            _ => (),
                        }
                        continue;
                    }
                    KeyCode::F(5) if snapshot_selection.is_none() => break "refresh",
                    _ if snapshot_selection.is_some() => {
                        let selection = snapshot_selection.as_mut().unwrap();
                        let len = snapshots
                            .and_then(|result| result.as_ref().ok())
                            .map_or(0, Vec::len);
                        selection.index = selection.index.min(len.saturating_sub(1));
                        let enabled = snapshot_buttons(machine.is_none(), len > 0);
                        match key.code {
                            KeyCode::Up | KeyCode::Down => {
                                selection.index = if key.code == KeyCode::Up {
                                    selection.index.saturating_sub(1)
                                } else {
                                    (selection.index + 1).min(len.saturating_sub(1))
                                };
                            }
                            KeyCode::Tab | KeyCode::Right | KeyCode::BackTab | KeyCode::Left => {
                                let current = selection.button;
                                let forward = matches!(key.code, KeyCode::Tab | KeyCode::Right);
                                selection.button = (1..=enabled.len())
                                    .map(|step| {
                                        let offset =
                                            if forward { step } else { enabled.len() - step };
                                        (current + offset) % enabled.len()
                                    })
                                    .find(|&i| enabled[i])
                                    .unwrap_or(current);
                            }
                            KeyCode::Enter if enabled[selection.button] => {
                                break SNAPSHOT_BUTTONS[selection.button].1;
                            }
                            _ => (),
                        }
                        continue;
                    }
                    KeyCode::Char('n') if ports.is_some() => break "nat",
                    KeyCode::F(3) if ports.is_some() => {
                        if machine
                            .is_some_and(|m| m.network().ports.as_ref().is_none_or(Vec::is_empty))
                            && let Some(command) = guests[selected].agent_setup_command()
                        {
                            status = match copy_agent_command(&command) {
                                Ok(message) => message.into(),
                                Err(error) => format!("No se pudo copiar el comando: {error}"),
                            };
                        }
                        continue;
                    }
                    KeyCode::PageDown | KeyCode::PageUp if ports.is_some() => {
                        let (rows, _) = port_panel_layout(terminal::size()?.1.saturating_sub(8));
                        let step = usize::from(rows[1]);
                        port_scroll = if key.code == KeyCode::PageDown {
                            port_scroll.saturating_add(step)
                        } else {
                            port_scroll.saturating_sub(step)
                        };
                        continue;
                    }
                    KeyCode::Down if ports.is_some() => {
                        port_scroll = 0;
                        ports = Some(
                            (ports.unwrap() + 1).min(
                                machine
                                    .and_then(|m| m.network().ports.as_ref())
                                    .map_or(0, Vec::len)
                                    .saturating_sub(1),
                            ),
                        );
                        continue;
                    }
                    KeyCode::Up if ports.is_some() => {
                        port_scroll = 0;
                        ports = ports.map(|n| n.saturating_sub(1));
                        continue;
                    }
                    KeyCode::Char('x') if machine.is_some() => break "quit",
                    KeyCode::Char('r') if machine.is_some() => break "reset",
                    KeyCode::Tab | KeyCode::Right => {
                        button = (button + 1) % actions.len();
                        continue;
                    }
                    KeyCode::BackTab | KeyCode::Left => {
                        button = (button + actions.len() - 1) % actions.len();
                        continue;
                    }
                    KeyCode::Enter => match actions[button].1 {
                        "back" => {
                            detail = None;
                            continue;
                        }
                        "logs" => {
                            logs = true;
                            log_offset = 0;
                            continue;
                        }
                        action => break action,
                    },
                    _ => continue,
                }
            }
            if job.is_some()
                && (matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                    || key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
            {
                if let Some(j) = job.as_mut()
                    && !j.label.starts_with("Espera")
                {
                    j.label = format!("Espera a que termine para salir · {}", j.label);
                }
                continue;
            }
            match key.code {
                KeyCode::Char('v') => break "verify",
                KeyCode::Char('o') if !disks.is_empty() => break "doctor",
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    selected = (selected + 1).min(disks.len().saturating_sub(1))
                }
                KeyCode::Char('x') if machine.is_some() => break "quit",
                KeyCode::Char('s') if machine.is_some() => break "shutdown",
                KeyCode::Char('r') if machine.is_some() => break "reset",
                KeyCode::Char('p') if machine.is_some() => break "pause",
                KeyCode::F(5) => break "refresh",
                KeyCode::Char('i') => break "install",
                KeyCode::Char('a') => break "add",
                KeyCode::Char('c') => break "restore",
                KeyCode::Char('u') => break "locations",
                KeyCode::Enter if !disks.is_empty() => {
                    detail = disks.get(selected).cloned();
                    usb_tab = None;
                    snapshot_selection = None;
                    ports = None;
                    button = 0;
                    logs = false;
                }
                KeyCode::Char('g') if !disks.is_empty() && machine.is_none() => break "start",
                KeyCode::Char('b') if !disks.is_empty() && machine.is_none() => break "boot",
                KeyCode::Char('e') if !disks.is_empty() && machine.is_none() => break "edit",
                KeyCode::Char('d') if !disks.is_empty() && machine.is_none() => break "delete",
                _ => (),
            }
        };
        let result = (|| -> Result<()> {
            if action == "usb" {
                let (name, request) = usb_request.take().ok_or("Selecciona una unidad USB")?;
                let connecting = matches!(&request, session::UsbControl::Attach { .. });
                if connecting
                    || confirm_action(
                        &format!("¿Ya expulsaste {name} dentro de la VM?"),
                        "Desconectar",
                    )?
                {
                    sessions
                        .get(&disks[selected])
                        .ok_or("La VM ya se cerró.")?
                        .control_usb(request)?;
                    status = if connecting {
                        "Unidad USB conectada".into()
                    } else {
                        "Retirada solicitada a QEMU".into()
                    };
                }
                if let Some(tab) = &mut usb_tab {
                    tab.checked = None;
                }
                return Ok(());
            }
            if action.starts_with("snapshot-") {
                let target = disk_cache
                    .get(&disks[selected])
                    .and_then(|(_, disk)| disk.snapshots.as_ref())
                    .and_then(|result| result.as_ref().ok())
                    .and_then(|list| list.get(snapshot_selection.unwrap_or_default().index));
                status = snapshot_prompt(&disks[selected], action, target)?.unwrap_or_default();
                return Ok(());
            }
            if action == "nat" {
                if edit_nat(&disks[selected])? {
                    status = "Reenvíos NAT guardados. Se aplicarán en el próximo arranque.".into();
                } else {
                    status.clear();
                }
                return Ok(());
            }
            if matches!(action, "export" | "restore" | "verify" | "clone") && job.is_some() {
                return Err("Hay una operación en curso".into());
            }
            if action == "job-finished" {
                return Ok(());
            }
            if action == "refresh" {
                return Ok(());
            }
            if matches!(action, "restore" | "verify") {
                let title = if action == "restore" {
                    "Importar copia"
                } else {
                    "Verificar copia"
                };
                if let Some(bundle) = browse(None, title, home, p)? {
                    let volume = p.volume_dir.clone();
                    job = Some(if action == "restore" {
                        CopyJob::restore(bundle, volume)
                    } else {
                        CopyJob::start(
                            format!("{title} {} → {}", bundle.display(), volume.display()),
                            move || Ok((backup::verify(&bundle, &volume).text(), None)),
                        )
                    });
                }
                return Ok(());
            }
            if action == "export" {
                if let Some(parent) = browse(None, "Destino de la copia", home, p)? {
                    let disk = &disks[selected];
                    let mut name = disk
                        .file_stem()
                        .ok_or("Nombre de disco inválido")?
                        .to_owned();
                    name.push("-copia");
                    let dest = parent.join(name);
                    let disk = disk.clone();
                    job = Some(CopyJob::start(
                        format!("Exportando {} → {}", disk.display(), dest.display()),
                        move || {
                            backup::export(&disk, &dest)?;
                            Ok((format!("Copia guardada en {}", dest.display()), None))
                        },
                    ));
                }
                return Ok(());
            }
            let kind = match action {
                "boot" | "install" => Some(ImageKind::Iso),
                "add" => Some(ImageKind::Qcow2),
                _ => None,
            };
            let image = if let Some(kind) = kind {
                match browse(Some(kind), &kind.extension().to_uppercase(), home, p)? {
                    Some(path) => Some(path),
                    None => return Ok(()),
                }
            } else {
                None
            };
            terminal::disable_raw_mode()?;
            execute!(io::stdout(), Clear(ClearType::All), MoveTo(0, 0), Show)?;
            let title = match action {
                "install" => "Instalar desde ISO",
                "boot" => "Arrancar con ISO",
                "add" => "Importar QCOW2",
                "locations" => "Ubicaciones",
                "edit" => "Editar VM",
                "storage" => "Almacenamiento",
                "history" => "Historial de la VM",
                "report" => "Resultado de la operación",
                "doctor" => "Diagnóstico de arranque",
                "export" => "Exportar copia",
                "clone" => "Clonar VM",
                "delete" => "Eliminar VM",
                "reset" => "Reiniciar VM",
                "quit" => "Forzar apagado",
                "pause" => "Pausa y reanudación",
                "shutdown" => "Apagar VM",
                _ => "Iniciar VM",
            };
            {
                let (w, _) = terminal::size()?;
                let mut out = io::stdout().lock();
                draw_header(&mut out, w, "KEMU  ◆  Administración")?;
                panel(&mut out, 0, 2, w, 3, title, Color::DarkCyan)?;
                let context = match action {
                    "locations" => Some(p.volume_dir.as_path()),
                    "install" | "add" | "boot" => image.as_deref(),
                    _ => disks.get(selected).map(PathBuf::as_path),
                };
                if let Some(path) = context {
                    let display = if matches!(action, "quit" | "reset" | "delete")
                        && let Some(name) = path.file_stem()
                    {
                        name.to_string_lossy()
                    } else {
                        path.to_string_lossy()
                    };
                    let guest = match action {
                        "locations" => None,
                        "install" | "add" => Some(guest::detect(path)),
                        _ => guests.get(selected).copied(),
                    };
                    let display = if let Some(guest) = guest {
                        format!("{} {display}", guest.icon)
                    } else {
                        display.into_owned()
                    };
                    label(&mut out, 2, 3, w.saturating_sub(4), &display, Color::White)?;
                }
                execute!(out, MoveTo(0, 6), ResetColor)?;
            }
            if matches!(action, "shutdown" | "reset" | "pause" | "quit") {
                let machine = sessions
                    .get_mut(&disks[selected])
                    .ok_or("La VM ya se cerró.")?;
                let confirmation = match action {
                    "quit" => Some(("¿Forzar el apagado de esta VM?", "Forzar apagado")),
                    "reset" => Some(("¿Reiniciar esta VM?", "Reiniciar VM")),
                    _ => None,
                };
                if let Some((question, option)) = confirmation {
                    println!("Se pueden perder los cambios sin guardar en la VM.");
                    if !confirm_action(question, option)? {
                        return Ok(());
                    }
                }
                machine.control(action)?;
                return Ok(());
            }
            match action {
                "clone" => {
                    let source = &disks[selected];
                    let cfg = vm::read_config(&source.with_extension("json"))?;
                    for rule in vm::nat_rules(&cfg)? {
                        println!(
                            "El clon omitirá el reenvío {rule} para dejar el puerto disponible a la original."
                        );
                    }
                    let suggested = format!(
                        "{}-clon",
                        source.file_stem().unwrap_or_default().to_string_lossy()
                    );
                    if let Some(name) = Text::new("Nombre de la nueva VM")
                        .with_default(&suggested)
                        .prompt_skippable()?
                    {
                        let source = source.clone();
                        let volume = p.volume_dir.clone();
                        job = Some(CopyJob::start(
                            format!("Clonando {} → {name}", source.display()),
                            move || {
                                let disk = backup::clone_vm(&source, &name, &volume)?;
                                Ok((format!("VM clonada en {}", disk.display()), Some(disk)))
                            },
                        ));
                    }
                    Ok(())
                }
                "history" => {
                    let mut entries =
                        session::history(&runtime::disk_state_dir(&disks[selected])?)?;
                    entries.reverse();
                    if entries.is_empty() {
                        entries.push("Sin eventos registrados.".into());
                    }
                    Select::new("Historial · eventos recientes", entries)
                        .with_help_message("↑↓ recorrer · Esc volver")
                        .prompt_skippable()?;
                    Ok(())
                }
                "report" => {
                    println!("{last_report}");
                    let mut options = vec!["Volver"];
                    if action == "report"
                        && last_disk.as_ref().is_some_and(|path| disks.contains(path))
                    {
                        options.push("Abrir VM");
                    }
                    if Select::new("Consulta", options).prompt_skippable()? == Some("Abrir VM") {
                        detail = last_disk.clone();
                        usb_tab = None;
                        logs = false;
                        ports = None;
                        snapshot_selection = None;
                        button = 0;
                    }
                    Ok(())
                }
                "storage" => vm::storage_menu(&disks[selected]),
                "doctor" => {
                    let result =
                        vm::doctor_output(disks.get(selected).map(PathBuf::as_path), false);
                    if let Err(error) = &result {
                        println!("{error}");
                    }
                    Select::new("Diagnóstico", vec!["Volver"]).prompt_skippable()?;
                    result
                }
                "locations" => configure_locations(home, config, p, |bundle, volume| {
                    if job.is_some() {
                        return Err("Hay una operación en curso".into());
                    }
                    job = Some(CopyJob::restore(bundle, volume));
                    Ok(())
                }),
                "install" | "add" => {
                    vm::dispatch(action, image, None, home, config, p, Some(&mut sessions))
                }
                "boot" => vm::dispatch(
                    "start",
                    disks.get(selected).cloned(),
                    image.as_deref(),
                    home,
                    config,
                    p,
                    Some(&mut sessions),
                ),
                _ => vm::dispatch(
                    action,
                    disks.get(selected).cloned(),
                    None,
                    home,
                    config,
                    p,
                    Some(&mut sessions),
                ),
            }
        })();
        drop(screen);
        status = match result {
            Err(e) if matches!(action, "start" | "boot") => {
                let error = e.to_string();
                let path = disks[selected].clone();
                archive.insert(path.clone(), error.lines().map(str::to_owned).collect());
                detail = Some(path);
                launch_error_summary(&error).into()
            }
            Err(e) => e.to_string(),
            Ok(())
                if matches!(
                    action,
                    "job-finished" | "export" | "restore" | "nat" | "clone" | "usb"
                ) || action.starts_with("snapshot-") =>
            {
                status
            }
            Ok(()) if action == "shutdown" => "Apagado solicitado al invitado".into(),
            Ok(()) => String::new(),
        };
    }
}

fn snapshot_prompt(
    path: &Path,
    action: &str,
    target: Option<&vm::Snapshot>,
) -> Result<Option<String>> {
    terminal::disable_raw_mode()?;
    execute!(io::stdout(), Clear(ClearType::All), MoveTo(0, 0), Show)?;
    let (width, _) = terminal::size()?;
    let mut out = io::stdout().lock();
    draw_header(
        &mut out,
        width,
        &format!(
            "KEMU  ◆  Snapshots · {}",
            path.file_stem().unwrap_or_default().to_string_lossy()
        ),
    )?;
    execute!(out, MoveTo(0, BODY_TOP))?;
    drop(out);
    if action == "snapshot-create" {
        let Some(name) = Text::new("Nombre del snapshot").prompt_skippable()? else {
            return Ok(None);
        };
        vm::change_snapshot(path, vm::SnapshotAction::Create(name.trim()))?;
        return Ok(Some("Snapshot creado.".into()));
    }
    let target = target.ok_or("Selecciona un snapshot.")?;
    let (zone, timezone_label) = snapshot_timezone();
    println!(
        "{} · {} ({timezone_label})",
        target.name.escape_default(),
        snapshot_date(target.date_sec, &zone)
    );
    let (question, option, operation, success) = if action == "snapshot-restore" {
        (
            "¿Restaurar el disco? Se perderán los cambios posteriores.",
            "Restaurar snapshot",
            vm::SnapshotAction::Restore(target),
            "Snapshot restaurado.",
        )
    } else {
        (
            "¿Eliminar este punto de restauración?",
            "Eliminar snapshot",
            vm::SnapshotAction::Delete(target),
            "Snapshot eliminado.",
        )
    };
    if !confirm_action(question, option)? {
        return Ok(None);
    }
    vm::change_snapshot(path, operation)?;
    Ok(Some(success.into()))
}

fn nat_fields(rule: Option<&vm::NatRule>) -> [String; 2] {
    match rule {
        Some(rule) => [rule.host.to_string(), rule.guest_port.to_string()],
        None => ["127.0.0.1:".into(), String::new()],
    }
}

fn edit_nat(path: &Path) -> Result<bool> {
    if runtime::disk_locked(path)? {
        return Err("Apaga la VM antes de editar sus reenvíos NAT.".into());
    }
    let original = vm::read_config(&path.with_extension("json"))?;
    if !vm::uses_nat(&original) {
        return Err("Selecciona NAT como tipo de conexión para editar los reenvíos.".into());
    }
    let mut rules = vm::nat_rules(&original)?;
    let initial_rules = serde_json::to_value(&rules)?;
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut selected = 0usize;
    let mut editing = None;
    let mut focus = 0;
    let mut protocol = vm::Protocol::Tcp;
    let mut fields = nat_fields(None);
    let mut cursor = fields[0].len();
    let mut message = "";

    loop {
        let (w, h) = terminal::size()?;
        let fits = w >= 44 && h >= 16;
        let list_rows = usize::from(h.saturating_sub(14));
        let draft_changed = protocol
            != editing
                .and_then(|i: usize| rules.get(i))
                .map_or(vm::Protocol::Tcp, |r| r.protocol)
            || fields != nat_fields(editing.and_then(|index| rules.get(index)));
        let mut out = io::stdout().lock();
        queue!(out, Hide, Clear(ClearType::All))?;
        if fits {
            draw_header(&mut out, w, &format!("KEMU  ◆  Reenvíos NAT · {name}"))?;
            panel(
                &mut out,
                0,
                2,
                w,
                6,
                if editing.is_some() {
                    "Editar regla"
                } else {
                    "Nueva regla"
                },
                Color::DarkBlue,
            )?;
            for (i, (title, value)) in ["IPv4:puerto host", "Puerto invitado"]
                .into_iter()
                .zip(&fields)
                .enumerate()
            {
                let marker = if focus == i { "›" } else { " " };
                label(
                    &mut out,
                    2,
                    3 + i as u16,
                    w - 4,
                    &format!("{marker} {title:<17} {value}"),
                    if focus == i {
                        Color::Yellow
                    } else {
                        Color::White
                    },
                )?;
            }
            label(
                &mut out,
                2,
                5,
                w - 4,
                &format!(
                    "{} Protocolo         [ {} ]",
                    if focus == 2 { "›" } else { " " },
                    protocol.as_str().to_uppercase()
                ),
                if focus == 2 {
                    Color::Yellow
                } else {
                    Color::White
                },
            )?;
            let action = if editing.is_some() {
                "Actualizar regla"
            } else {
                "Agregar regla"
            };
            label(
                &mut out,
                4,
                6,
                w - 6,
                &format!("[ {action} ]"),
                if focus == 3 {
                    Color::Yellow
                } else {
                    Color::Cyan
                },
            )?;
            panel(
                &mut out,
                0,
                8,
                w,
                h - 12,
                &format!("Reglas agregadas ({})", rules.len()),
                if focus == 4 {
                    Color::Cyan
                } else {
                    Color::DarkBlue
                },
            )?;
            if rules.is_empty() {
                label(&mut out, 2, 9, w - 4, "Sin reglas", Color::Grey)?;
            }
            let first = (selected + 1).saturating_sub(list_rows);
            for (i, rule) in rules.iter().enumerate().skip(first).take(list_rows) {
                let marker = if editing == Some(i) {
                    "*"
                } else if focus == 4 && selected == i {
                    "›"
                } else {
                    " "
                };
                label(
                    &mut out,
                    2,
                    9 + (i - first) as u16,
                    w - 4,
                    &format!("{marker} {rule}"),
                    if focus == 4 && selected == i {
                        Color::Yellow
                    } else {
                        Color::White
                    },
                )?;
            }
            label(
                &mut out,
                0,
                h - 3,
                w,
                if message.is_empty() {
                    "Las reglas se aplican en el próximo arranque."
                } else {
                    message
                },
                if message.is_empty() {
                    Color::Grey
                } else {
                    Color::Yellow
                },
            )?;
            label(
                &mut out,
                0,
                h - 2,
                w,
                if focus == 4 {
                    "↑↓ elegir · Enter editar · Supr quitar"
                } else if focus == 2 {
                    "← → protocolo · Enter avanzar"
                } else {
                    "Enter avanzar/aplicar · Ctrl+U limpiar campo"
                },
                Color::Cyan,
            )?;
            label(
                &mut out,
                0,
                h - 1,
                w,
                if draft_changed || editing.is_some() {
                    "Tab cambiar · F2 guardar · Esc cancelar regla"
                } else {
                    "Tab cambiar · F2 guardar · Esc descartar"
                },
                Color::Cyan,
            )?;
            if focus < 2 {
                queue!(out, MoveTo(22 + cursor as u16, 3 + focus as u16), Show)?;
            }
        } else {
            draw_header(&mut out, w, "Amplía la terminal · Esc cancelar")?;
        }
        out.flush()?;
        drop(out);

        if !event::poll(HOST_REFRESH)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('c') {
            return Ok(false);
        }
        if key.code == KeyCode::Esc {
            if draft_changed || editing.is_some() {
                editing = None;
                fields = nat_fields(None);
                protocol = vm::Protocol::Tcp;
                focus = 0;
                cursor = fields[0].len();
                message = "Edición de regla cancelada.";
                continue;
            }
            return Ok(false);
        }
        if !fits {
            continue;
        }
        message = "";
        match key.code {
            KeyCode::F(2) => {
                if draft_changed {
                    message = "Aplica primero la regla del formulario.";
                    continue;
                }
                let updated_rules = serde_json::to_value(&rules)?;
                if updated_rules == initial_rules {
                    return Ok(false);
                }
                if let Some(error) = rules.iter().enumerate().find_map(|(index, rule)| {
                    if rule.guest_port == 0 {
                        return Some("El puerto invitado debe estar entre 1 y 65535.");
                    }
                    nat_host_error(&rules, index, rule.host, rule.protocol)
                }) {
                    message = error;
                    continue;
                }
                let mut updated = original.clone();
                updated.as_object_mut().unwrap().remove("reenvios_tcp");
                updated["reenvios_nat"] = updated_rules;
                vm::save_config_edit(path, &original, &updated)?;
                return Ok(true);
            }
            KeyCode::Tab | KeyCode::BackTab => {
                focus = (focus + if key.code == KeyCode::Tab { 1 } else { 4 }) % 5;
                cursor = fields.get(focus).map_or(0, String::len);
            }
            KeyCode::Up if focus == 4 => selected = selected.saturating_sub(1),
            KeyCode::Down if focus == 4 => {
                selected = (selected + 1).min(rules.len().saturating_sub(1))
            }
            KeyCode::Enter | KeyCode::Delete if focus == 4 && selected < rules.len() => {
                if draft_changed {
                    message = "Aplica o cancela la regla del formulario primero.";
                    continue;
                }
                if key.code == KeyCode::Delete {
                    rules.remove(selected);
                    selected = selected.min(rules.len().saturating_sub(1));
                    editing = None;
                    fields = nat_fields(None);
                    protocol = vm::Protocol::Tcp;
                    message = "Regla quitada. F2 guarda los cambios.";
                } else {
                    editing = Some(selected);
                    fields = nat_fields(rules.get(selected));
                    protocol = rules[selected].protocol;
                    focus = 0;
                    cursor = fields[0].len();
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if focus == 2 => {
                protocol = match protocol {
                    vm::Protocol::Tcp => vm::Protocol::Udp,
                    vm::Protocol::Udp => vm::Protocol::Tcp,
                };
            }
            KeyCode::Enter if focus == 1 || focus == 2 => {
                focus += 1;
            }
            KeyCode::Enter if focus == 0 => {
                focus = 1;
                cursor = fields[1].len();
            }
            KeyCode::Enter if focus < 4 => {
                let index = editing.unwrap_or(rules.len());
                match parse_nat_rule(&fields, &rules, index, protocol) {
                    Ok(rule) => {
                        if let Some(current) = rules.get_mut(index) {
                            *current = rule;
                        } else {
                            rules.push(rule);
                        }
                        selected = index;
                        editing = None;
                        fields = nat_fields(None);
                        protocol = vm::Protocol::Tcp;
                        focus = 0;
                        cursor = fields[0].len();
                        message = "Regla aplicada. F2 guarda los cambios.";
                    }
                    Err((field, error)) => {
                        focus = field;
                        cursor = fields[field].len();
                        message = error;
                    }
                }
            }
            _ if focus < 2 => {
                let value = &mut fields[focus];
                match key.code {
                    KeyCode::Left => cursor = cursor.saturating_sub(1),
                    KeyCode::Right => cursor = (cursor + 1).min(value.len()),
                    KeyCode::Home => cursor = 0,
                    KeyCode::End => cursor = value.len(),
                    KeyCode::Backspace if cursor > 0 => {
                        cursor -= 1;
                        value.remove(cursor);
                    }
                    KeyCode::Delete if cursor < value.len() => {
                        value.remove(cursor);
                    }
                    KeyCode::Char('u') if control => {
                        value.clear();
                        cursor = 0;
                    }
                    KeyCode::Char(c)
                        if !control
                            && (c.is_ascii_digit() || focus == 0 && matches!(c, '.' | ':'))
                            && value.len() < if focus == 0 { 21 } else { 5 } =>
                    {
                        value.insert(cursor, c);
                        cursor += 1;
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }
}

fn parse_nat_rule(
    fields: &[String; 2],
    rules: &[vm::NatRule],
    index: usize,
    protocol: vm::Protocol,
) -> std::result::Result<vm::NatRule, (usize, &'static str)> {
    let host = fields[0]
        .parse()
        .map_err(|_| (0, "Usa una IPv4 y un puerto entre 1 y 65535."))?;
    if let Some(error) = nat_host_error(rules, index, host, protocol) {
        return Err((0, error));
    }
    let guest_port = fields[1]
        .parse::<std::num::NonZeroU16>()
        .map_err(|_| (1, "El puerto invitado debe estar entre 1 y 65535."))?;
    Ok(vm::NatRule {
        protocol,
        host,
        guest_port: guest_port.get(),
    })
}

fn nat_host_error(
    rules: &[vm::NatRule],
    index: usize,
    host: std::net::SocketAddrV4,
    protocol: vm::Protocol,
) -> Option<&'static str> {
    if host.port() == 0 {
        return Some("El puerto del host debe estar entre 1 y 65535.");
    }
    rules
        .iter()
        .enumerate()
        .any(|(i, rule)| {
            i != index
                && protocol == rule.protocol
                && rule.host.port() == host.port()
                && (rule.host.ip() == host.ip()
                    || rule.host.ip().is_unspecified()
                    || host.ip().is_unspecified())
        })
        .then_some("El puerto del host se superpone con otra regla NAT de esta VM.")
}

#[test]
fn nat_accepts_distinct_protocols_on_the_same_port() {
    let cfg = serde_json::json!({"reenvios_tcp":[{"host":"0.0.0.0:5353","guest_port":53}]});
    let mut rules = vm::nat_rules(&cfg).unwrap();
    let fields = ["127.0.0.1:5353".into(), "53".into()];
    assert!(parse_nat_rule(&fields, &rules, 1, vm::Protocol::Tcp).is_err());
    rules.push(parse_nat_rule(&fields, &rules, 1, vm::Protocol::Udp).unwrap());
    let saved = serde_json::json!({"reenvios_nat":rules});
    let loaded = vm::nat_rules(&saved).unwrap();
    assert_eq!(loaded[0].protocol.as_str(), "tcp");
    assert_eq!(loaded[1].protocol.as_str(), "udp");
    assert!(parse_nat_rule(&fields, &loaded, 2, vm::Protocol::Udp).is_err());
}

fn entries(dir: &Path, kind: Option<ImageKind>) -> io::Result<Vec<(bool, PathBuf)>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
                continue;
            }
        }
        let path = entry.path();
        let folder = path.is_dir();
        if folder || (kind.is_some_and(|k| has_extension(&path, k.extension())) && path.is_file()) {
            paths.push((folder, path));
        }
    }
    paths.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(paths)
}

fn directory_column(
    out: &mut impl Write,
    (x, width): (u16, u16),
    height: u16,
    title: &str,
    files: &[(bool, PathBuf)],
    selected: Option<usize>,
    color: Color,
) -> io::Result<()> {
    panel(out, x, 5, width, height, title, color)?;
    let rows = usize::from(height.saturating_sub(2));
    let first = selected.map_or(0, |index| (index + 1).saturating_sub(rows));
    for (i, (folder, path)) in files.iter().enumerate().skip(first).take(rows) {
        let active = selected == Some(i);
        let mark = if active { "›" } else { " " };
        let suffix = if *folder { "/" } else { "" };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let text_color = if active {
            Color::Yellow
        } else if *folder {
            Color::Cyan
        } else {
            Color::White
        };
        label(
            out,
            x + 2,
            6 + (i - first) as u16,
            width.saturating_sub(4),
            &format!("{mark} {name}{suffix}"),
            text_color,
        )?;
    }
    if files.is_empty() && rows > 0 {
        label(
            out,
            x + 2,
            6,
            width.saturating_sub(4),
            "Sin coincidencias",
            Color::DarkGrey,
        )?;
    }
    Ok(())
}

fn browse(
    kind: Option<ImageKind>,
    title: &str,
    home: &Path,
    p: &Preferences,
) -> Result<Option<PathBuf>> {
    let roots: Vec<_> = p
        .image_dirs
        .iter()
        .map(PathBuf::as_path)
        .chain(p.volumes.keys().map(PathBuf::as_path))
        .chain([p.volume_dir.as_path(), home])
        .filter(|d| d.is_dir())
        .collect();
    let mut root = 0;
    let mut dir = roots.first().copied().unwrap_or(home).to_owned();
    let mut query = String::new();
    let mut filtering = false;
    let mut message = String::new();
    let mut restore = None;
    loop {
        let files = entries(&dir, kind)?;
        let parent = dir
            .parent()
            .and_then(|path| entries(path, kind).ok())
            .unwrap_or_default();
        let parent_index = parent.iter().position(|(_, path)| path == &dir);
        let mut index = restore
            .take()
            .and_then(|old| files.iter().position(|(_, path)| path == &old))
            .unwrap_or(0);
        let mut preview = None;

        let next = loop {
            let needle = query.to_lowercase();
            let visible: Vec<_> = files
                .iter()
                .filter(|(_, p)| {
                    p.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&needle)
                })
                .cloned()
                .collect();
            index = index.min(visible.len().saturating_sub(1));
            let (w, h) = terminal::size()?;
            {
                let mut out = io::stdout().lock();
                queue!(out, Clear(ClearType::All))?;
                draw_header(&mut out, w, &format!("KEMU  ◆  Explorador  /  {title}"))?;
                panel(&mut out, 0, 2, w, 3, "Filtro", Color::DarkCyan)?;
                label(
                    &mut out,
                    2,
                    3,
                    w.saturating_sub(4),
                    &format!("/ {query}  {message}"),
                    Color::Yellow,
                )?;
                let height = h.saturating_sub(7);
                if h >= 10 {
                    let side = if w >= 76 { w / 4 } else { 0 };
                    let right = if w >= 54 { w / 3 } else { 0 };
                    let center = w - side - right;
                    if side > 0 {
                        directory_column(
                            &mut out,
                            (0, side),
                            height,
                            "Carpeta superior",
                            &parent,
                            parent_index,
                            Color::DarkCyan,
                        )?;
                    }
                    directory_column(
                        &mut out,
                        (side, center),
                        height,
                        &dir.display().to_string(),
                        &visible,
                        Some(index),
                        Color::DarkBlue,
                    )?;
                    if right > 0 {
                        let x = w - right;
                        match visible.get(index) {
                            Some((true, path)) => {
                                if preview.as_ref().is_none_or(|(cached, _)| cached != path) {
                                    preview = Some((path.clone(), entries(path, kind)));
                                }
                                match &preview.as_ref().unwrap().1 {
                                    Ok(contents) => directory_column(
                                        &mut out,
                                        (x, right),
                                        height,
                                        &path.file_name().unwrap_or_default().to_string_lossy(),
                                        contents,
                                        None,
                                        Color::DarkCyan,
                                    )?,
                                    Err(error) => {
                                        panel(
                                            &mut out,
                                            x,
                                            5,
                                            right,
                                            height,
                                            "Vista previa",
                                            Color::DarkCyan,
                                        )?;
                                        label(
                                            &mut out,
                                            x + 2,
                                            6,
                                            right - 4,
                                            &error.to_string(),
                                            Color::Yellow,
                                        )?;
                                    }
                                }
                            }
                            selected => {
                                panel(
                                    &mut out,
                                    x,
                                    5,
                                    right,
                                    height,
                                    "Vista previa",
                                    Color::DarkCyan,
                                )?;
                                if let Some((_, file)) = selected {
                                    label(
                                        &mut out,
                                        x + 2,
                                        6,
                                        right - 4,
                                        &file.file_name().unwrap_or_default().to_string_lossy(),
                                        Color::White,
                                    )?;
                                    if height >= 4
                                        && let Ok(meta) = file.metadata()
                                    {
                                        label(
                                            &mut out,
                                            x + 2,
                                            7,
                                            right - 4,
                                            &format!("{:.1} MiB", meta.len() as f64 / 1048576.),
                                            Color::Cyan,
                                        )?;
                                    }
                                }
                            }
                        }
                    }
                }
                label(
                    &mut out,
                    0,
                    h.saturating_sub(2),
                    w,
                    if kind.is_none() {
                        "↑↓ mover   ← subir   → entrar   Enter usar carpeta actual"
                    } else {
                        "↑↓/jk mover   ←/h subir   →/l entrar   Enter elegir"
                    },
                    Color::Cyan,
                )?;
                label(
                    &mut out,
                    0,
                    h.saturating_sub(1),
                    w,
                    if filtering {
                        "Escribe para filtrar · Enter aplicar · Esc limpiar"
                    } else {
                        "/ filtrar   Tab ubicación   Esc volver"
                    },
                    Color::Cyan,
                )?;
                out.flush()?;
            }
            if !event::poll(HOST_REFRESH)? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                return Ok(None);
            }
            if filtering {
                match key.code {
                    KeyCode::Esc => {
                        filtering = false;
                        query.clear();
                    }
                    KeyCode::Enter => filtering = false,
                    KeyCode::Backspace => {
                        query.pop();
                        index = 0;
                    }
                    KeyCode::Char(c) => {
                        query.push(c);
                        index = 0;
                    }
                    _ => (),
                }
                continue;
            }
            let target = match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(None),
                KeyCode::Char('/') => {
                    filtering = true;
                    continue;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    index = index.saturating_add(1);
                    continue;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    index = index.saturating_sub(1);
                    continue;
                }
                KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => {
                    dir.parent().map(Path::to_owned)
                }
                KeyCode::Tab if !roots.is_empty() => {
                    root = (root + 1) % roots.len();
                    Some(roots[root].to_owned())
                }
                KeyCode::Home => Some(home.to_owned()),
                KeyCode::Enter if kind.is_none() => return Ok(Some(dir)),
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => match visible.get(index) {
                    Some((true, path)) => Some(path.clone()),
                    Some((false, path)) if key.code == KeyCode::Enter => {
                        return Ok(Some(path.clone()));
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(path) = target {
                match fs::read_dir(&path) {
                    Ok(_) => {
                        if dir.parent() == Some(path.as_path()) {
                            restore = Some(dir.clone());
                        }
                        break path;
                    }
                    Err(e) => message = e.to_string(),
                }
            }
        };
        dir = next;
        query.clear();
        message.clear();
    }
}

#[test]
fn browser_keeps_directories_and_only_requested_image_type() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("sub")).unwrap();
    fs::create_dir(root.path().join(".oculta")).unwrap();
    for name in [
        "boot.ISO",
        "guest.qcow2",
        "other.txt",
        ".boot.iso",
        ".guest.qcow2",
    ] {
        fs::write(root.path().join(name), []).unwrap();
    }
    for (kind, name) in [
        (ImageKind::Iso, "boot.ISO"),
        (ImageKind::Qcow2, "guest.qcow2"),
    ] {
        let items = entries(root.path(), Some(kind)).unwrap();
        assert_eq!(
            items,
            vec![
                (true, root.path().join("sub")),
                (false, root.path().join(name))
            ]
        );
    }
}

#[test]
fn power_buttons_follow_the_selected_machine_state() {
    let off = buttons(None);
    assert_eq!(off[0], ("Encender", "start"));
    assert!(!off.iter().any(|(_, action)| *action == "shutdown"));
    for paused in [false, true] {
        let items = buttons(Some(paused));
        assert_eq!(items[0].0, if paused { "Reanudar" } else { "Pausar" });
        assert!(!items.iter().any(|(_, action)| *action == "start"));
        assert!(items.iter().any(|(_, action)| *action == "shutdown"));
    }
}

pub(super) struct Creation {
    pub name: String,
    pub config: serde_json::Value,
    pub size: Option<u32>,
}

fn setting_icon(name: &str) -> &'static str {
    match name {
        "Nombre" => "",
        "Sistema invitado" => "",
        "RAM" => RAM_ICON,
        "vCPU" => "",
        "Red" => "",
        "Interfaz puente" => "",
        "Disco (GiB)" => "",
        "Firmware" => "",
        "Secure Boot" => "",
        "TPM 2.0" => "",
        "Agente invitado" => "",
        "Portapapeles" => "",
        "Video" => "",
        "Audio" => "",
        _ => "",
    }
}

fn selected_audio(label: &str) -> Result<serde_json::Value> {
    let audio = crate::audio::Audio::OPTIONS
        .iter()
        .copied()
        .find(|audio| audio.label() == label)
        .ok_or("Opción de audio inválida")?;
    Ok(serde_json::to_value(audio)?)
}

fn selected_video(label: &str) -> Result<serde_json::Value> {
    let video = crate::video::Video::OPTIONS
        .into_iter()
        .find(|video| video.label() == label)
        .ok_or("Opción de video inválida")?;
    Ok(serde_json::to_value(video)?)
}

pub(super) fn creation_form(
    image: Option<&Path>,
    directory: &Path,
    import: bool,
    in_tui: bool,
) -> Result<Option<Creation>> {
    let _screen = if in_tui { None } else { Some(Screen::enter()?) };
    terminal::enable_raw_mode()?;
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
            let _ = execute!(io::stdout(), Show);
        }
    }
    let _restore = Restore;
    const AGENT_FIELD: usize = 10;
    use crate::{audio::Audio, video::Video};
    const CLIPBOARD_FIELD: usize = 11;
    const VIDEO_FIELD: usize = 12;
    const AUDIO_FIELD: usize = 13;
    let names = [
        "Nombre",
        "Sistema invitado",
        "RAM",
        "vCPU",
        "Red",
        "Interfaz puente",
        "Disco (GiB)",
        "Firmware",
        "Secure Boot",
        "TPM 2.0",
        "Agente invitado",
        "Portapapeles",
        "Video",
        "Audio",
    ];
    let video_choices = Video::OPTIONS.map(Video::label);
    let audio_choices = Audio::OPTIONS
        .iter()
        .copied()
        .map(Audio::label)
        .collect::<Vec<_>>();
    let mut values = [
        "",
        "Linux",
        "2",
        "2",
        "NAT",
        "br0",
        "20",
        "BIOS",
        "No",
        "No",
        "Sí",
        "No",
        Video::Auto.label(),
        Audio::Disabled.label(),
    ]
    .map(String::from);
    let mut ram_unit = 'G';
    let options: Vec<_> = guest::OPTIONS.iter().map(|g| g.name).collect();
    let initial = image.map(guest::detect).unwrap_or(&guest::OPTIONS[0]);
    values[1] = initial.name.into();
    let windows_defaults = |v: &mut [String]| {
        let modern = v[1] == "Windows" && !import;
        v[7] = if modern { "UEFI (OVMF)" } else { "BIOS" }.into();
        v[8] = if modern { "Sí" } else { "No" }.into();
        v[9] = if modern && cfg!(target_os = "linux") {
            "Sí"
        } else {
            "No"
        }
        .into();
    };
    windows_defaults(&mut values);
    if values[1] == "Windows" && !import {
        values[2] = "4".into();
        values[6] = "64".into();
    }
    let mut focus = 0usize;
    let mut replace = true;
    let mut error = "";
    loop {
        let hardware = session::Hardware {
            uefi: values[7] != "BIOS",
            secure_boot: values[7] != "BIOS" && values[8] == "Sí",
            tpm2: values[9] == "Sí",
        };
        let snapshots_unavailable = !hardware.supports_disk_snapshots();
        let locked = |i| match i {
            8 if values[7] == "BIOS" => Some("requiere UEFI"),
            9 if !cfg!(target_os = "linux") => Some("requiere Linux"),
            AUDIO_FIELD if values[1] == "Windows" => Some("solo invitados Linux"),
            _ => None,
        };
        let displayed: Vec<_> = (0..names.len())
            .filter(|&i| {
                (i != 5 || values[4] == "Bridge")
                    && (i != 6 || !import)
                    && (!import
                        || i < 7
                        || matches!(i, CLIPBOARD_FIELD | VIDEO_FIELD | AUDIO_FIELD)
                        || (i < AGENT_FIELD && values[1] == "Windows" && locked(i).is_none()))
            })
            .collect();
        let fields: Vec<_> = displayed
            .iter()
            .copied()
            .filter(|&i| locked(i).is_none())
            .collect();
        let field = fields.get(focus).copied();
        let (w, h) = terminal::size()?;
        let mut out = io::stdout().lock();
        queue!(out, Hide, Clear(ClearType::All))?;
        let guest = guest::OPTIONS
            .iter()
            .find(|guest| guest.name == values[1])
            .unwrap();
        let mut info = Vec::new();
        if !import && values[AGENT_FIELD] == "Sí" {
            info.push((Color::Cyan, AGENT_INSTALL_HELP));
            info.extend(guest.agent_install_steps().map(|step| (Color::White, step)));
        }
        if snapshots_unavailable {
            info.push((Color::Yellow, SNAPSHOTS_UNAVAILABLE));
        }
        let form_height = displayed.len() as u16 + 2;
        let max_info_rows = h.saturating_sub(2 + form_height + 3 + 2);
        let info: Vec<_> = info
            .into_iter()
            .flat_map(|(color, text)| {
                wrap_log(text, w.saturating_sub(4).max(1))
                    .into_iter()
                    .map(move |line| (color, line))
            })
            .take(usize::from(max_info_rows))
            .collect();
        let info_height = if info.is_empty() {
            0
        } else {
            info.len() as u16 + 2
        };
        let gap = u16::from(info_height > 0 && h > 2 + form_height + info_height + 3);
        let content_height = form_height + gap + info_height;
        let compact = h < 6 + content_height + 3;
        let form_y = if compact { 2 } else { 6 };
        let min_height = (form_y + content_height + 3).max(18);
        if w >= 38 && h >= min_height {
            draw_header(
                &mut out,
                w,
                if import {
                    "KEMU  ◆  Importar QCOW2"
                } else {
                    "KEMU  ◆  Instalar máquina virtual"
                },
            )?;
            if !compact {
                panel(
                    &mut out,
                    0,
                    2,
                    w,
                    4,
                    "\u{f0a0} Almacenamiento",
                    Color::DarkCyan,
                )?;
                let source = image
                    .map(|p| format!("{} {}", initial.icon, p.display()))
                    .unwrap_or_else(|| "Sin ISO".into());
                label(&mut out, 2, 3, w - 4, &source, Color::White)?;
                let target = directory.join(format!(
                    "{}.qcow2",
                    if values[0].is_empty() {
                        "<nombre>"
                    } else {
                        &values[0]
                    }
                ));
                label(
                    &mut out,
                    2,
                    4,
                    w - 4,
                    &format!("{} {}", guest.icon, target.display()),
                    Color::DarkGrey,
                )?;
            }
            panel(
                &mut out,
                0,
                form_y,
                w,
                form_height,
                "\u{f013} Configuración",
                Color::DarkBlue,
            )?;
            let label_width = 16 + usize::from((w - 38).min(3));
            for (row, &i) in displayed.iter().enumerate() {
                let active = field == Some(i);
                let reason = locked(i);
                let prefix = if active { "›" } else { " " };
                let suffix = if reason.is_some() {
                    ""
                } else if i == 1 || i == 4 || i >= 7 {
                    "  ‹ ›"
                } else if active && i != 2 {
                    "▏"
                } else {
                    ""
                };
                let display = if i == 1 {
                    format!("{} {}", guest.icon, guest.name)
                } else if i == 2 {
                    format!("{} ‹{ram_unit}B›", values[i])
                } else if i == AUDIO_FIELD && reason.is_some() {
                    format!("{} · solo Linux", Audio::Disabled.label())
                } else if let Some(reason) = reason {
                    format!("No · {reason}")
                } else {
                    values[i].clone()
                };
                label(
                    &mut out,
                    2,
                    form_y + 1 + row as u16,
                    w - 4,
                    &format!(
                        "{prefix} {} {:label_width$} {display}{suffix}",
                        setting_icon(names[i]),
                        names[i]
                    ),
                    if active {
                        Color::Yellow
                    } else if reason.is_some() {
                        Color::DarkGrey
                    } else {
                        Color::White
                    },
                )?;
            }
            if info_height > 0 {
                let info_y = form_y + form_height + gap;
                panel(
                    &mut out,
                    0,
                    info_y,
                    w,
                    info_height,
                    "Información",
                    Color::DarkCyan,
                )?;
                for (row, (color, line)) in info.iter().enumerate() {
                    label(&mut out, 2, info_y + 1 + row as u16, w - 4, line, *color)?;
                }
            }
            label(
                &mut out,
                0,
                h - 3,
                w,
                if import {
                    "[ Importar máquina ]"
                } else {
                    "[ Crear máquina ]"
                },
                if field.is_none() {
                    Color::Yellow
                } else {
                    Color::Cyan
                },
            )?;
            let hint = if error.is_empty() && field == Some(CLIPBOARD_FIELD) {
                CLIPBOARD_HELP
            } else {
                error
            };
            label(&mut out, 0, h - 2, w, hint, Color::Yellow)?;
            label(
                &mut out,
                0,
                h - 1,
                w,
                "↑↓ Tab campo   ←→ opción   Enter avanzar/crear   Esc cancelar",
                Color::Cyan,
            )?;
        } else {
            draw_header(&mut out, w, "Amplía la terminal · Esc cancelar")?;
        }
        out.flush()?;
        drop(out);
        if !event::poll(HOST_REFRESH)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == KeyCode::Esc
            || key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(None);
        }
        if w < 38 || h < min_height {
            continue;
        }
        let choices: &[&str] = match field {
            Some(1) => &options,
            Some(7) => &["BIOS", "UEFI (OVMF)"],
            Some(8 | 9 | AGENT_FIELD | CLIPBOARD_FIELD) => &["Sí", "No"],
            Some(4) => &["NAT", "Ninguna", "Bridge"],
            Some(VIDEO_FIELD) => &video_choices,
            Some(AUDIO_FIELD) => &audio_choices,
            _ => &[],
        };
        match key.code {
            KeyCode::Enter if field.is_none() => {
                let size = values[6].parse::<u32>().ok().filter(|v| *v > 0);
                let ram = vm::normalize_ram(&format!("{}{ram_unit}", values[2]));
                let invalid = if values[0].is_empty()
                    || !values[0]
                        .chars()
                        .all(|c| c.is_alphanumeric() || "-_".contains(c))
                {
                    Some((0, "Usa letras, números, guion o guion bajo para el nombre."))
                } else if ["qcow2", "json"]
                    .iter()
                    .any(|ext| directory.join(format!("{}.{ext}", values[0])).exists())
                {
                    Some((0, "Ya existe una VM con ese nombre."))
                } else if ram.is_none() {
                    Some((2, "Ingresa una cantidad de RAM válida."))
                } else if values[3].parse::<u32>().unwrap_or(0) == 0 {
                    Some((3, "Ingresa una cantidad positiva de vCPU."))
                } else if values[4] == "Bridge" && values[5].trim().is_empty() {
                    Some((5, "Indica la interfaz puente."))
                } else if !import && size.is_none() {
                    Some((6, "Ingresa un tamaño de disco positivo."))
                } else {
                    None
                };
                if let Some((i, msg)) = invalid {
                    focus = fields.iter().position(|f| *f == i).unwrap();
                    error = msg;
                    replace = true;
                    continue;
                }
                let mut config =
                    serde_json::json!({"ram":ram,"cpu":values[3],"tipo_conexion":values[4]});
                config["clipboard"] = (values[CLIPBOARD_FIELD] == "Sí").into();
                config["video"] = selected_video(&values[VIDEO_FIELD])?;
                config["audio"] = selected_audio(&values[AUDIO_FIELD])?;
                guest::OPTIONS
                    .iter()
                    .find(|g| g.name == values[1])
                    .unwrap()
                    .save(&mut config);
                if !import || values[1] == "Windows" {
                    config["hardware"] = serde_json::to_value(hardware)?;
                }
                if !import {
                    config["setup_guest_agent"] = (values[AGENT_FIELD] == "Sí").into();
                }
                if values[4] == "Bridge" {
                    config["nombre_bridge"] = values[5].trim().into();
                }
                return Ok(Some(Creation {
                    name: values[0].clone(),
                    config,
                    size: if import { None } else { size },
                }));
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Enter => {
                focus = (focus + 1) % (fields.len() + 1);
                replace = true;
            }
            KeyCode::Up | KeyCode::BackTab => {
                focus = (focus + fields.len()) % (fields.len() + 1);
                replace = true;
            }
            KeyCode::Left | KeyCode::Right if field == Some(2) => {
                ram_unit = if ram_unit == 'G' { 'M' } else { 'G' };
            }
            KeyCode::Left | KeyCode::Right if !choices.is_empty() => {
                let i = field.unwrap();
                let current = choices.iter().position(|v| *v == values[i]).unwrap_or(0);
                let delta = if key.code == KeyCode::Right {
                    1
                } else {
                    choices.len() - 1
                };
                let was_windows = values[1] == "Windows";
                values[i] = choices[(current + delta) % choices.len()].into();
                if i == 1 && was_windows != (values[1] == "Windows") {
                    windows_defaults(&mut values);
                    if values[1] == "Windows" {
                        values[AUDIO_FIELD] = Audio::Disabled.label().into();
                    }
                    if !import && values[1] == "Windows" {
                        if values[2] == "2" && ram_unit == 'G' {
                            values[2] = "4".into();
                        }
                        if values[6] == "20" {
                            values[6] = "64".into();
                        }
                    }
                }
            }
            KeyCode::Backspace if choices.is_empty() => {
                if let Some(i) = field {
                    values[i].pop();
                    replace = false;
                }
            }
            KeyCode::Char(c) if choices.is_empty() && !c.is_control() => {
                if let Some(i) = field {
                    if i == 2 && (!c.is_ascii_digit() || (!replace && values[i].len() == 10)) {
                        continue;
                    }
                    if replace {
                        values[i].clear();
                        replace = false;
                    }
                    values[i].push(c);
                    error = "";
                }
            }
            _ => (),
        }
    }
}

pub(super) fn clear_creation_form() -> io::Result<()> {
    execute!(io::stdout(), Clear(ClearType::All), MoveTo(0, 0))
}

pub(super) fn edit_form(path: &Path, cfg: &serde_json::Value) -> Result<Option<serde_json::Value>> {
    let _screen = Screen::enter()?;
    use crate::{audio::Audio, video::Video};
    const CLIPBOARD_FIELD: usize = 10;
    const VIDEO_FIELD: usize = 11;
    const AUDIO_FIELD: usize = 12;
    let names = [
        "RAM",
        "vCPU",
        "Red",
        "Interfaz puente",
        "Sistema invitado",
        "Firmware",
        "Secure Boot",
        "TPM 2.0",
        "Nombre",
        "Disco (GiB)",
        "Portapapeles",
        "Video",
        "Audio",
    ];
    let video_choices = Video::OPTIONS.map(Video::label);
    let audio_choices = Audio::OPTIONS
        .iter()
        .copied()
        .map(Audio::label)
        .collect::<Vec<_>>();
    let guests: Vec<_> = guest::OPTIONS.iter().map(|item| item.name).collect();
    let hw = &cfg["hardware"];
    if !hw.is_null() && !hw.is_object() {
        return Err("Configuración de hardware inválida".into());
    }
    let toggle = |key: &str| {
        if hw[key].as_bool().unwrap_or(false) {
            "Sí"
        } else {
            "No"
        }
    };
    let original = [
        cfg["ram"].as_str().unwrap_or("2G").into(),
        match &cfg["cpu"] {
            serde_json::Value::Number(n) => n.to_string(),
            v => v.as_str().unwrap_or("2").into(),
        },
        cfg["tipo_conexion"].as_str().unwrap_or("NAT").into(),
        cfg["nombre_bridge"].as_str().unwrap_or("br0").into(),
        guest::configured(cfg, path).name.into(),
        if hw["uefi"] == true { "UEFI" } else { "BIOS" }.into(),
        toggle("secure_boot").into(),
        toggle("tpm2").into(),
        path.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        vm::disk_info(path)
            .ok()
            .and_then(|info| info["virtual-size"].as_u64())
            .map(|bytes| format!("{}", bytes as f64 / 1073741824.0))
            .unwrap_or_else(|| "—".into()),
        if cfg["clipboard"] == true {
            "Sí"
        } else {
            "No"
        }
        .into(),
        Video::from_config(cfg)?.label().into(),
        Audio::for_guest(cfg, guest::configured(cfg, path).name)?
            .label()
            .into(),
    ];
    let mut draft = original.clone();
    let mut cursor = 1usize;
    let mut replace = true;
    let mut review = false;
    let mut message = "";
    loop {
        let order = [
            8,
            4,
            0,
            1,
            2,
            3,
            9,
            5,
            6,
            7,
            CLIPBOARD_FIELD,
            VIDEO_FIELD,
            AUDIO_FIELD,
        ];
        let locked = |i| match i {
            8 | 9 => Some("solo lectura"),
            3 if !draft[2].contains("Bridge") => Some("requiere Bridge"),
            6 if draft[5] != "UEFI" => Some("requiere UEFI"),
            7 if !cfg!(target_os = "linux") => Some("requiere Linux"),
            AUDIO_FIELD if draft[4] == "Windows" => Some("solo Linux"),
            _ => None,
        };
        let fields: Vec<_> = order
            .iter()
            .copied()
            .filter(|&i| locked(i).is_none())
            .collect();
        cursor = cursor.min(fields.len());
        let field = fields.get(cursor).copied();
        let changes: Vec<_> = (0..names.len())
            .filter(|&i| draft[i] != original[i])
            .collect();
        let (w, h) = terminal::size()?;
        let mut out = io::stdout().lock();
        queue!(out, Clear(ClearType::All))?;
        let fits = w >= 38 && h >= 14 && (!review || usize::from(h - 8) >= changes.len());
        if fits {
            draw_header(
                &mut out,
                w,
                &format!(
                    "KEMU  ◆  Editar VM  /  {}",
                    path.file_stem().unwrap_or_default().to_string_lossy()
                ),
            )?;
            let top = if review { 2 } else { 6 };
            let rows = usize::from(h - top - 6).min(order.len());
            if !review {
                panel(&mut out, 0, 2, w, 4, " Almacenamiento", Color::DarkCyan)?;
                label(
                    &mut out,
                    2,
                    3,
                    w - 4,
                    &format!(
                        " {}",
                        cfg["installation_iso"]
                            .as_str()
                            .unwrap_or("Sin ISO asociada")
                    ),
                    Color::Grey,
                )?;
                label(
                    &mut out,
                    2,
                    4,
                    w - 4,
                    &format!(" {}", path.display()),
                    Color::White,
                )?;
            }
            let title = if review {
                " Revisar cambios"
            } else {
                " Configuración"
            };
            panel(&mut out, 0, top, w, rows as u16 + 2, title, Color::DarkBlue)?;
            if review {
                for (row, &i) in changes.iter().take(rows).enumerate() {
                    label(
                        &mut out,
                        2,
                        3 + row as u16,
                        w - 4,
                        &format!(
                            "{} {}   {} → {}",
                            setting_icon(names[i]),
                            names[i],
                            original[i],
                            draft[i]
                        ),
                        Color::White,
                    )?;
                }
            } else {
                let position = field
                    .and_then(|i| order.iter().position(|&n| n == i))
                    .unwrap_or(order.len() - 1);
                let first = (position + 1).saturating_sub(rows);
                for (row, &i) in order.iter().skip(first).take(rows).enumerate() {
                    let active = field == Some(i);
                    let mark = if active { "›" } else { " " };
                    let lock = locked(i);
                    let suffix = if let Some(reason) = lock {
                        format!("  · {reason}")
                    } else if matches!(
                        i,
                        2 | 4 | 5 | 6 | 7 | CLIPBOARD_FIELD | VIDEO_FIELD | AUDIO_FIELD
                    ) {
                        "  ‹ ›".into()
                    } else {
                        String::new()
                    };
                    let changed = if changes.contains(&i) { " *" } else { "" };
                    let icon = if i == 4 {
                        guests
                            .iter()
                            .position(|&name| name == draft[4])
                            .map(|n| guest::OPTIONS[n].icon)
                            .unwrap_or(setting_icon(names[i]))
                    } else {
                        setting_icon(names[i])
                    };
                    let state = if lock.is_some() { "" } else { mark };
                    label(
                        &mut out,
                        2,
                        top + 1 + row as u16,
                        w - 4,
                        &format!(
                            "{state} {icon} {:<16} {}{changed}{suffix}",
                            names[i], draft[i]
                        ),
                        if active {
                            Color::Yellow
                        } else if lock.is_some() {
                            Color::DarkGrey
                        } else {
                            Color::White
                        },
                    )?;
                }
            }
            label(
                &mut out,
                1,
                h - 4,
                w - 2,
                if review {
                    "[ Guardar cambios ]"
                } else {
                    "[ Revisar cambios ]"
                },
                if review || field.is_none() {
                    Color::Yellow
                } else {
                    Color::Cyan
                },
            )?;
            let hint = if !message.is_empty() {
                message
            } else if review && changes.iter().any(|i| (4..=7).contains(i)) {
                "Cambiar el sistema o el firmware puede afectar el arranque."
            } else if review && (changes.contains(&VIDEO_FIELD) || changes.contains(&AUDIO_FIELD)) {
                "Los ajustes de audio y video se aplican al próximo arranque."
            } else if review && changes.contains(&CLIPBOARD_FIELD) {
                "El portapapeles se aplica al próximo arranque."
            } else if field == Some(AUDIO_FIELD) {
                "PipeWire usa la salida nativa. Silenciado conserva la tarjeta virtual."
            } else if field == Some(VIDEO_FIELD) {
                "OpenGL requiere un invitado Linux con Mesa/VirGL."
            } else if field == Some(CLIPBOARD_FIELD) {
                CLIPBOARD_HELP
            } else if field == Some(0) {
                "RAM: 2G equivale a 2 GiB. También puedes escribir 512M."
            } else if matches!(field, Some(1 | 3)) {
                "Escribe para reemplazar el valor actual."
            } else {
                ""
            };
            label(&mut out, 1, h - 3, w - 2, hint, Color::Yellow)?;
            label(
                &mut out,
                1,
                h - 1,
                w - 2,
                if review {
                    "Enter guardar   Esc volver"
                } else {
                    "↑↓ campo   ←→ opción   F2 revisar   Esc cancelar"
                },
                Color::Cyan,
            )?;
        } else {
            draw_header(&mut out, w, "Amplía la terminal · Esc cancelar")?;
        }
        out.flush()?;
        drop(out);
        if !event::poll(HOST_REFRESH)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == KeyCode::Esc {
            if review {
                review = false;
                continue;
            }
            return Ok(None);
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(None);
        }
        if !fits {
            continue;
        }
        if review {
            if key.code != KeyCode::Enter || key.kind == KeyEventKind::Repeat {
                continue;
            }
            let mut updated = cfg.clone();
            for i in changes {
                match i {
                    0 => updated["ram"] = vm::normalize_ram(&draft[0]).unwrap().into(),
                    1 => updated["cpu"] = draft[1].clone().into(),
                    2 => updated["tipo_conexion"] = draft[2].clone().into(),
                    3 => updated["nombre_bridge"] = draft[3].trim().into(),
                    4 => guest::OPTIONS
                        .iter()
                        .find(|g| g.name == draft[4])
                        .unwrap()
                        .save(&mut updated),
                    5 => updated["hardware"]["uefi"] = (draft[5] == "UEFI").into(),
                    6 => updated["hardware"]["secure_boot"] = (draft[6] == "Sí").into(),
                    7 => updated["hardware"]["tpm2"] = (draft[7] == "Sí").into(),
                    CLIPBOARD_FIELD => updated["clipboard"] = (draft[i] == "Sí").into(),
                    VIDEO_FIELD => updated["video"] = selected_video(&draft[i])?,
                    AUDIO_FIELD => {
                        updated["audio"] = selected_audio(&draft[i])?;
                        updated.as_object_mut().unwrap().remove("silent_audio");
                    }
                    _ => unreachable!(),
                }
            }
            if draft[4] == "Windows" {
                updated["audio"] = serde_json::to_value(Audio::Disabled)?;
                updated.as_object_mut().unwrap().remove("silent_audio");
            }
            return Ok(Some(updated));
        }
        let choices: &[&str] = match field {
            Some(2) => &["NAT", "Bridge", "Ninguna"],
            Some(4) => &guests,
            Some(5) => &["BIOS", "UEFI"],
            Some(6 | 7 | CLIPBOARD_FIELD) => &["No", "Sí"],
            Some(VIDEO_FIELD) => &video_choices,
            Some(AUDIO_FIELD) => &audio_choices,
            _ => &[],
        };
        message = "";
        match key.code {
            KeyCode::F(2) | KeyCode::Enter if field.is_none() || key.code == KeyCode::F(2) => {
                message = if changes.is_empty() {
                    "No hay cambios para guardar."
                } else if vm::normalize_ram(&draft[0]).is_none() {
                    "RAM inválida. Ejemplos: 2G, 512M."
                } else if draft[1].parse::<u32>().unwrap_or(0) == 0 {
                    "vCPU debe ser un entero positivo."
                } else if draft[2].contains("Bridge")
                    && (draft[3].trim().is_empty() || draft[3].contains(','))
                {
                    "Indica una interfaz puente válida."
                } else {
                    review = true;
                    ""
                };
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Enter => {
                cursor = (cursor + 1) % (fields.len() + 1);
                replace = true;
            }
            KeyCode::Up | KeyCode::BackTab => {
                cursor = (cursor + fields.len()) % (fields.len() + 1);
                replace = true;
            }
            KeyCode::Left | KeyCode::Right if !choices.is_empty() => {
                let i = field.unwrap();
                let current = choices.iter().position(|&v| v == draft[i]).unwrap_or(0);
                let step = if key.code == KeyCode::Right {
                    1
                } else {
                    choices.len() - 1
                };
                draft[i] = choices[(current + step) % choices.len()].into();
                if i == 4 && draft[4] == "Windows" {
                    draft[AUDIO_FIELD] = Audio::Disabled.label().into();
                }
                if i == 5 && draft[5] == "BIOS" {
                    draft[6] = "No".into();
                }
            }
            KeyCode::Backspace if choices.is_empty() => {
                if let Some(i) = field {
                    draft[i].pop();
                    replace = false;
                }
            }
            KeyCode::Char(c) if choices.is_empty() && !c.is_control() => {
                if let Some(i) = field {
                    if replace {
                        draft[i].clear();
                        replace = false;
                    }
                    draft[i].push(c);
                }
            }
            _ => {}
        }
    }
}

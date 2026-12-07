use super::*;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{IsTerminal, Write};
use unicode_width::UnicodeWidthChar;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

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

fn cpu_status(machine: Option<&runtime::Machine>) -> &'static str {
    const EXPLANATION: &str = "CPU >100 %: QEMU suma el uso por núcleo.";
    match machine {
        Some(m) if m.booted_with_iso && !m.paused && m.metrics.cpu_above_one_core() => {
            "Modo instalación (ISO) · CPU >100 %: uso sumado por núcleo."
        }
        Some(m) if m.booted_with_iso && !m.paused => "Modo instalación (ISO)",
        Some(m) if !m.paused && m.metrics.cpu_above_one_core() => EXPLANATION,
        _ => "",
    }
}

fn draw(
    disks: &[PathBuf],
    selected: usize,
    status: &str,
    sessions: &runtime::Sessions,
) -> Result<()> {
    let (w, h) = terminal::size()?;
    let mut out = io::stdout().lock();
    queue!(out, Clear(ClearType::All))?;
    if h < 10 || w < 42 {
        label(
            &mut out,
            0,
            0,
            w,
            "Amplía la terminal · q salir",
            Color::Yellow,
        )?;
    } else {
        let split = (u32::from(w) * 2 / 5) as u16;
        let active = disks.get(selected).and_then(|path| sessions.get(path));
        let paused = sessions.values().filter(|m| m.paused).count();
        label(
            &mut out,
            0,
            0,
            w,
            &format!(
                "KEMU  ◆  Inventario    {} VM   {} activas   {} pausadas",
                disks.len(),
                sessions.len() - paused,
                paused
            ),
            Color::Cyan,
        )?;
        label(&mut out, 0, 1, w, cpu_status(active), Color::Yellow)?;
        let height = h - 7;
        panel(&mut out, 0, 2, split, height, " Máquinas ", Color::DarkCyan)?;
        panel(
            &mut out,
            split,
            2,
            w - split,
            height,
            if active.is_some() {
                " Recursos en vivo "
            } else {
                " Hardware "
            },
            Color::DarkBlue,
        )?;
        let rows = usize::from(height - 2);
        let first = (selected + 1).saturating_sub(rows);
        for (i, path) in disks.iter().enumerate().skip(first).take(rows) {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            let (mark, color) = if i == selected {
                ("›", Color::Cyan)
            } else {
                (" ", Color::White)
            };
            label(
                &mut out,
                1,
                (3 + i - first) as u16,
                split - 2,
                &format!(
                    "{mark} {name}{}",
                    sessions
                        .get(path)
                        .map(|m| if m.paused { " [pausada]" } else { " [activa]" })
                        .unwrap_or(" [apagada]")
                ),
                color,
            )?;
        }
        if let Some(path) = disks.get(selected) {
            let info = if let Some(m) = sessions.get(path) {
                m.metrics.lines()
            } else {
                (|| -> Result<Vec<String>> {
                    let cfg: serde_json::Value =
                        serde_json::from_reader(fs::File::open(path.with_extension("json"))?)?;
                    let guest = cfg["guest"]
                        .as_str()
                        .or_else(|| path.parent()?.file_name()?.to_str())
                        .unwrap_or("—");
                    let cpu = &cfg["cpu"];
                    Ok(vec![
                        guest.to_owned(),
                        format!("RAM   {}", cfg["ram"].as_str().unwrap_or("2G")),
                        format!(
                            "vCPU  {}",
                            cpu.as_str()
                                .map(String::from)
                                .unwrap_or_else(|| cpu.to_string())
                        ),
                        format!("Red   {}", cfg["tipo_conexion"].as_str().unwrap_or("NAT")),
                        path.display().to_string(),
                    ])
                })()
                .unwrap_or_else(|e| vec![format!("Configuración: {e}")])
            };
            for (i, line) in info.iter().take(rows).enumerate() {
                let color = if active.is_some() {
                    [Color::Cyan, Color::Green, Color::Yellow][(i / 2) % 3]
                } else {
                    Color::White
                };
                label(
                    &mut out,
                    split + 2,
                    3 + i as u16,
                    w - split - 3,
                    line,
                    color,
                )?;
            }
        } else {
            label(&mut out, 1, 3, split - 2, "Sin máquinas", Color::White)?;
        }
        let actions = match active.map(|m| m.paused) {
            Some(true) => "[p Reanudar] [s Apagar] [R Reiniciar] [X Forzar apagado]",
            Some(false) => "[p Pausar] [s Apagar] [R Reiniciar] [X Forzar apagado]",
            None if !disks.is_empty() => "[g Encender] [b Con ISO] [e Editar] [d Eliminar]",
            None => "[i Instalar] [a Importar]",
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
            "i instalar  a importar  u ubicaciones  r actualizar  q salir",
            Color::Cyan,
        )?;
    }
    out.flush()?;
    Ok(())
}

type Button = (&'static str, &'static str);
fn buttons(paused: Option<bool>) -> Vec<Button> {
    let mut items = match paused {
        None => vec![("Encender", "start"), ("Con ISO", "boot")],
        Some(paused) => vec![
            (if paused { "Reanudar" } else { "Pausar" }, "pause"),
            ("Apagar", "shutdown"),
            ("Reiniciar", "reset"),
            ("Forzar apagado", "quit"),
        ],
    };
    items.extend([("Ver logs", "logs"), ("Volver", "back")]);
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
        "QEMU no pudo iniciar. Pulsa l para ver el error en Logs."
    }
}

fn draw_charts(
    out: &mut impl Write,
    metrics: &crate::metrics::Metrics,
    w: u16,
    h: u16,
) -> Result<()> {
    let charts = metrics.charts();
    if charts.is_empty() {
        panel(out, 0, 2, w, 3, "Recursos en vivo", Color::DarkBlue)?;
        label(
            out,
            2,
            3,
            w.saturating_sub(4),
            "Midiendo recursos…",
            Color::Cyan,
        )?;
        return Ok(());
    }
    let colors = [
        Color::Cyan,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
    ];
    if w >= 44 && h >= 20 {
        let columns = if w >= 90 { 3 } else { 2 };
        let width = w / columns;
        for (i, c) in charts.iter().enumerate() {
            let x = i as u16 % columns * width;
            let y = 2 + i as u16 / columns * 4;
            panel(out, x, y, width, 4, c.title, colors[i])?;
            label(out, x + 2, y + 1, width - 4, &c.value, Color::White)?;
            let skip = c.graph.chars().count().saturating_sub((width - 4) as usize);
            label(
                out,
                x + 2,
                y + 2,
                width - 4,
                &c.graph.chars().skip(skip).collect::<String>(),
                colors[i],
            )?;
        }
    } else {
        panel(
            out,
            0,
            2,
            w,
            h.saturating_sub(8),
            "Recursos en vivo",
            Color::DarkBlue,
        )?;
        for (i, c) in charts
            .iter()
            .take(h.saturating_sub(10) as usize)
            .enumerate()
        {
            label(
                out,
                2,
                3 + i as u16,
                w.saturating_sub(4),
                &format!("{}  {}  {}", c.title, c.value, c.graph),
                colors[i],
            )?;
        }
    }
    Ok(())
}

fn details(
    path: &Path,
    machine: Option<&runtime::Machine>,
    button: usize,
    log_offset: Option<usize>,
    history: &[String],
    status: &str,
) -> Result<()> {
    let logs = log_offset.is_some();
    let (w, h) = terminal::size()?;
    let mut out = io::stdout().lock();
    queue!(out, Clear(ClearType::All))?;
    if w < 36 || h < 13 {
        label(
            &mut out,
            0,
            0,
            w,
            "Amplía la terminal · Esc volver",
            Color::Yellow,
        )?;
        out.flush()?;
        return Ok(());
    }
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    label(
        &mut out,
        0,
        0,
        w,
        &format!(
            "KEMU  ◆  {name}  /  {}",
            if logs { "Logs" } else { "Detalles" }
        ),
        Color::Cyan,
    )?;
    label(&mut out, 0, 1, w, cpu_status(machine), Color::Yellow)?;
    let body_height = if logs { h - 4 } else { h - 8 };
    let rows = usize::from(body_height - 2);
    if logs || machine.is_none() {
        panel(
            &mut out,
            0,
            2,
            w,
            body_height,
            if logs {
                "Logs de QEMU"
            } else {
                "Máquina virtual"
            },
            if logs {
                Color::DarkBlue
            } else {
                Color::DarkCyan
            },
        )?;
    }
    let lines = if logs {
        let mut v = machine.map(|m| m.logs()).unwrap_or_default();
        v.extend_from_slice(history);
        if v.is_empty() {
            v.push("Sin registros en esta sesión".into());
        }
        let wrapped: Vec<_> = v.iter().flat_map(|line| wrap_log(line, w - 4)).collect();
        let offset = log_offset
            .unwrap_or_default()
            .min(wrapped.len().saturating_sub(rows));
        wrapped
            .into_iter()
            .rev()
            .skip(offset)
            .take(rows)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    } else if let Some(m) = machine {
        draw_charts(&mut out, &m.metrics, w, h)?;
        Vec::new()
    } else {
        vec!["Apagada".into(), path.display().to_string()]
    };
    for (i, line) in lines.iter().take(rows).enumerate() {
        label(&mut out, 2, 3 + i as u16, w - 4, line, Color::White)?;
    }
    if !logs {
        panel(&mut out, 0, h - 6, w, 4, "Acciones", Color::DarkCyan)?;
        for (i, (title, _)) in buttons(machine.map(|m| m.paused)).iter().enumerate() {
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
    label(&mut out, 0, h.saturating_sub(2), w, status, Color::Yellow)?;
    label(
        &mut out,
        0,
        h.saturating_sub(1),
        w,
        if logs {
            "↑ ↓ desplazar   Esc volver"
        } else {
            "← → Tab seleccionar   Enter activar   l logs   Esc volver"
        },
        Color::Cyan,
    )?;
    out.flush()?;
    Ok(())
}

pub(super) fn run(home: &Path, config: &Path, p: &mut Preferences) -> Result<()> {
    if !io::stdout().is_terminal() {
        return Err("Abre una terminal interactiva o ejecuta kemu help.".into());
    }
    let mut sessions = runtime::Sessions::new();
    let mut detail = None::<PathBuf>;
    let mut logs = false;
    let mut log_offset: usize = 0;
    let mut button = 0usize;
    let mut archive = std::collections::BTreeMap::<PathBuf, Vec<String>>::new();
    let mut selected = 0usize;
    let mut status = String::new();
    loop {
        let disks = vm::inventory(home, p)?;
        selected = selected.min(disks.len().saturating_sub(1));
        let screen = Screen::enter()?;
        let action = loop {
            sessions.retain(|path, m| {
                if m.finished() {
                    archive.insert(path.clone(), m.logs());
                    false
                } else {
                    m.sample();
                    true
                }
            });
            if let Some(path) = detail.as_ref() {
                if let Some(i) = disks.iter().position(|p| p == path) {
                    selected = i;
                    button = button.min(buttons(sessions.get(path).map(|m| m.paused)).len() - 1);
                    details(
                        path,
                        sessions.get(path),
                        button,
                        logs.then_some(log_offset),
                        archive.get(path).map(Vec::as_slice).unwrap_or_default(),
                        &status,
                    )?;
                } else {
                    detail = None;
                    continue;
                }
            } else {
                draw(&disks, selected, &status, &sessions)?;
            }
            if !sessions.is_empty() && !event::poll(std::time::Duration::from_secs(1))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let machine = disks.get(selected).and_then(|path| sessions.get(path));
            if detail.is_some() {
                let actions = buttons(machine.map(|m| m.paused));
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if logs {
                            logs = false;
                        } else {
                            detail = None;
                        }
                        continue;
                    }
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
            match key.code {
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    selected = (selected + 1).min(disks.len().saturating_sub(1))
                }
                KeyCode::Char('X') if machine.is_some() => break "quit",
                KeyCode::Char('s') if machine.is_some() => break "shutdown",
                KeyCode::Char('R') if machine.is_some() => break "reset",
                KeyCode::Char('p') if machine.is_some() => break "pause",
                KeyCode::Char('r') => break "refresh",
                KeyCode::Char('i') => break "install",
                KeyCode::Char('a') => break "add",
                KeyCode::Char('u') => break "locations",
                KeyCode::Enter if !disks.is_empty() => {
                    detail = disks.get(selected).cloned();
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
            if action == "refresh" {
                return Ok(());
            }
            let kind = match action {
                "boot" | "install" => Some(ImageKind::Iso),
                "add" => Some(ImageKind::Qcow2),
                _ => None,
            };
            let image = if let Some(kind) = kind {
                match browse(kind, home, p)? {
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
                label(&mut out, 0, 0, w, "KEMU  ◆  Administración", Color::Cyan)?;
                panel(&mut out, 0, 2, w, 3, title, Color::DarkCyan)?;
                let context = match action {
                    "locations" => Some(p.volume_dir.as_path()),
                    "install" | "add" | "boot" => image.as_deref(),
                    _ => disks.get(selected).map(PathBuf::as_path),
                };
                if let Some(path) = context {
                    label(
                        &mut out,
                        2,
                        3,
                        w.saturating_sub(4),
                        &path.display().to_string(),
                        Color::White,
                    )?;
                }
                execute!(out, MoveTo(0, 6), ResetColor)?;
            }
            if matches!(action, "shutdown" | "reset" | "pause" | "quit") {
                let machine = sessions
                    .get_mut(&disks[selected])
                    .ok_or("Inicia esta VM desde esta sesión para controlarla.")?;
                if action=="reset" && !inquire::Confirm::new("¿Reiniciar el hardware virtual ahora? Se pueden perder cambios sin guardar.").with_default(false).prompt()?{return Ok(())}
                if action == "quit"
                    && !inquire::Confirm::new(
                        "¿Forzar el apagado? Se perderán los cambios sin guardar.",
                    )
                    .with_default(false)
                    .prompt()?
                {
                    return Ok(());
                }
                machine.control(action)?;
                return Ok(());
            }
            match action {
                "locations" => configure_locations(home, config, p),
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
            Ok(()) if action == "shutdown" => "Apagado solicitado al invitado".into(),
            Ok(()) => String::new(),
        };
    }
}

fn entries(dir: &Path, kind: ImageKind) -> io::Result<Vec<(bool, PathBuf)>> {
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
        if folder || (has_extension(&path, kind.extension()) && path.is_file()) {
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

fn browse(kind: ImageKind, home: &Path, p: &Preferences) -> Result<Option<PathBuf>> {
    let roots: Vec<_> = p
        .image_dirs
        .iter()
        .map(PathBuf::as_path)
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
                label(
                    &mut out,
                    0,
                    0,
                    w,
                    &format!(
                        "KEMU  ◆  Explorador  /  {}",
                        kind.extension().to_uppercase()
                    ),
                    Color::Cyan,
                )?;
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
                    "↑↓/jk mover   ←/h subir   →/l entrar   Enter elegir",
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
        let items = entries(root.path(), kind).unwrap();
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
    let names = [
        "Nombre",
        "Sistema invitado",
        "RAM",
        "vCPU",
        "Red",
        "Interfaz puente",
        "Disco (GiB)",
    ];
    let mut values = ["", "Linux", "2G", "2", "NAT", "br0", "20"].map(String::from);
    let mut focus = 0usize;
    let mut replace = true;
    let mut error = "";
    loop {
        let fields: Vec<_> = (0..names.len())
            .filter(|i| (*i != 5 || values[4] == "Bridge") && (*i != 6 || !import))
            .collect();
        let field = fields.get(focus).copied();
        let (w, h) = terminal::size()?;
        let mut out = io::stdout().lock();
        queue!(out, Hide, Clear(ClearType::All))?;
        if w >= 38 && h >= 18 {
            label(
                &mut out,
                0,
                0,
                w,
                if import {
                    "KEMU  ◆  Importar QCOW2"
                } else {
                    "KEMU  ◆  Instalar máquina virtual"
                },
                Color::Cyan,
            )?;
            panel(&mut out, 0, 2, w, 4, "Almacenamiento", Color::DarkCyan)?;
            let source = image
                .map(|p| p.display().to_string())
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
                &target.display().to_string(),
                Color::DarkGrey,
            )?;
            panel(
                &mut out,
                0,
                6,
                w,
                fields.len() as u16 + 2,
                "Configuración",
                Color::DarkBlue,
            )?;
            for (row, &i) in fields.iter().enumerate() {
                let active = focus == row;
                let prefix = if active { "›" } else { " " };
                let suffix = if i == 1 || i == 4 {
                    "  ‹ ›"
                } else if active {
                    "▏"
                } else {
                    ""
                };
                label(
                    &mut out,
                    2,
                    7 + row as u16,
                    w - 4,
                    &format!("{prefix} {:16} {}{suffix}", names[i], values[i]),
                    if active { Color::Yellow } else { Color::White },
                )?;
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
            label(&mut out, 0, h - 2, w, error, Color::Yellow)?;
            label(
                &mut out,
                0,
                h - 1,
                w,
                "↑↓ Tab campo   ←→ opción   Enter avanzar/crear   Esc cancelar",
                Color::Cyan,
            )?;
        } else {
            label(
                &mut out,
                0,
                0,
                w,
                "Amplía la terminal · Esc cancelar",
                Color::Yellow,
            )?;
        }
        out.flush()?;
        drop(out);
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
        if w < 38 || h < 18 {
            continue;
        }
        let choices: &[&str] = match field {
            Some(1) => &["Linux", "Windows"],
            Some(4) => &["NAT", "Ninguna", "Bridge"],
            _ => &[],
        };
        match key.code {
            KeyCode::Enter if field.is_none() => {
                let size = values[6].parse::<u32>().ok().filter(|v| *v > 0);
                let ram = vm::normalize_ram(&values[2]);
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
                    Some((2, "RAM inválida. Por ejemplo: 2G o 512M."))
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
                let mut config = serde_json::json!({"guest":values[1],"ram":ram,"cpu":values[3],"tipo_conexion":values[4]});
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
            KeyCode::Left | KeyCode::Right if !choices.is_empty() => {
                let i = field.unwrap();
                let current = choices.iter().position(|v| *v == values[i]).unwrap_or(0);
                let delta = if key.code == KeyCode::Right {
                    1
                } else {
                    choices.len() - 1
                };
                values[i] = choices[(current + delta) % choices.len()].into();
            }
            KeyCode::Backspace if choices.is_empty() => {
                if let Some(i) = field {
                    values[i].pop();
                    replace = false;
                }
            }
            KeyCode::Char(c) if choices.is_empty() && !c.is_control() => {
                if let Some(i) = field {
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

mod audio;
mod backup;
mod guest;
mod hardware;
mod mac;
mod metrics;
mod network;
mod preferences;
mod runtime;
mod session;
mod tui;
mod update;
mod usb;
mod video;
mod vm;

use std::{
    collections::BTreeSet,
    env,
    error::Error,
    fs, io,
    path::{self, Path, PathBuf},
    process::ExitCode,
};

use inquire::{InquireError, Select, Text, validator::Validation};
use preferences::{Preferences, create_directory, has_extension};

#[derive(Clone, Copy)]
enum ImageKind {
    Iso,
    Qcow2,
}

impl ImageKind {
    fn extension(self) -> &'static str {
        match self {
            Self::Iso => "iso",
            Self::Qcow2 => "qcow2",
        }
    }
}

fn confirm_action(question: &str, action: &str) -> Result<bool, InquireError> {
    match Select::new(question, vec!["Cancelar", action])
        .without_filtering()
        .with_help_message("↑↓ elegir · Enter confirmar · Esc cancelar")
        .prompt()
    {
        Ok(choice) => Ok(choice == action),
        Err(InquireError::OperationCanceled | InquireError::OperationInterrupted) => Ok(false),
        Err(error) => Err(error),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => match error.downcast_ref::<InquireError>() {
            Some(InquireError::OperationCanceled | InquireError::OperationInterrupted) => {
                println!("Operación cancelada.");
                ExitCode::SUCCESS
            }
            Some(InquireError::NotTTY) => {
                eprintln!("Ejecuta Kemu en una terminal interactiva.");
                ExitCode::FAILURE
            }
            _ => {
                eprintln!("Kemu: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    if command.as_deref() == Some("--session-worker".as_ref()) {
        let disk = PathBuf::from(args.next().ok_or("Falta el disco de la sesión")?);
        let start = PathBuf::from(
            args.next()
                .ok_or("Falta el archivo de inicio de la sesión")?,
        );
        return Ok(session::worker(&disk, &start)?);
    }
    if command.as_deref() == Some("update".as_ref()) {
        if args.next().is_some() {
            return Err("Uso: kemu update".into());
        }
        return update::install();
    }
    let home =
        env::home_dir().ok_or_else(|| io::Error::other("No se encontró tu carpeta personal."))?;
    let config_path = Preferences::config_path(&home);
    let mut preferences = Preferences::load(&config_path, &home)?;

    if let Some(cmd) = command {
        if cmd == "export" || cmd == "restore" || cmd == "verify" {
            let source = PathBuf::from(args.next().ok_or("Indica la VM o carpeta de copia.")?);
            let destination = args.next().map(PathBuf::from);
            if args.next().is_some() {
                return Err("Demasiados argumentos".into());
            }
            if cmd == "verify" {
                let report = backup::verify(
                    &source,
                    destination.as_deref().unwrap_or(&preferences.volume_dir),
                );
                println!("{}", report.text());
                return if report.failed() {
                    Err("Hay comprobaciones pendientes o fallidas.".into())
                } else {
                    Ok(())
                };
            }
            if cmd == "restore" {
                let disk = backup::restore(
                    &source,
                    destination.as_deref().unwrap_or(&preferences.volume_dir),
                )?;
                if destination.is_some() {
                    let volume = disk.parent().unwrap().to_owned();
                    preferences.volumes.entry(volume).or_default();
                    preferences.save(&config_path)?;
                }
                println!("VM restaurada en {}", disk.display());
            } else {
                let dest = destination.ok_or("Indica una carpeta nueva para la copia.")?;
                let disks: Vec<_> = vm::inventory(&home, &preferences)?
                    .into_iter()
                    .filter(|d| vm::matches_vm(d, &source))
                    .collect();
                let [disk] = disks.as_slice() else {
                    return Err("Indica una VM existente y única.".into());
                };
                backup::export(disk, &dest)?;
                println!("Copia guardada en {}", dest.display());
            }
            return Ok(());
        }
        if cmd == "status" || cmd == "doctor" {
            let mut json = false;
            let mut target = None;
            for arg in args {
                if arg == "--json" && !json {
                    json = true;
                } else if arg == "--json" || target.replace(PathBuf::from(arg)).is_some() {
                    return Err(format!("Uso: kemu {} [VM] [--json]", cmd.to_string_lossy()).into());
                }
            }
            if cmd == "doctor" {
                let disk = if let Some(name) = target {
                    let matches: Vec<_> = vm::inventory(&home, &preferences)?
                        .into_iter()
                        .filter(|d| vm::matches_vm(d, &name))
                        .collect();
                    let [disk] = matches.as_slice() else {
                        return Err("Indica una VM existente y única por ruta.".into());
                    };
                    Some(disk.clone())
                } else {
                    None
                };
                return vm::doctor_output(disk.as_deref(), json);
            }
            return vm::status(&home, &preferences, target.as_deref(), json);
        }
        let arg = args.next().map(PathBuf::from);
        let iso = match args.next() {
            Some(flag) if cmd == "start" && flag == "--iso" => Some(PathBuf::from(
                args.next().ok_or("Falta la ruta después de --iso")?,
            )),
            Some(_) => return Err("Argumento inesperado".into()),
            None => None,
        };
        if args.next().is_some() {
            return Err("Demasiados argumentos".into());
        }
        return vm::dispatch(
            cmd.to_str().ok_or("Comando inválido")?,
            arg,
            iso.as_deref(),
            &home,
            &config_path,
            &mut preferences,
            None,
        );
    }
    tui::run(&home, &config_path, &mut preferences)
}

fn choose_image(
    kind: ImageKind,
    home: &Path,
    preferences: &Preferences,
) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let extension = kind.extension();
    let matches = |path: &Path| has_extension(path, extension) && path.is_file();
    let mut paths: Vec<_> = preferences
        .recent_files
        .iter()
        .filter(|path| matches(path))
        .cloned()
        .collect();
    let mut found = BTreeSet::new();
    for directory in &preferences.image_dirs {
        if let Ok(entries) = fs::read_dir(directory) {
            found.extend(
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.to_str().is_some() && matches(path)),
            );
        }
    }
    for recent in &paths {
        found.remove(recent);
    }
    paths.extend(found);

    let suggestions: Vec<_> = paths
        .into_iter()
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect();
    let question = format!("Ruta {}:", extension.to_ascii_uppercase());
    let input = Text::new(&question)
        .with_help_message("Pega una ruta o usa ↑/↓. Los recientes aparecen primero.")
        .with_autocomplete(move |input: &str| {
            let query = input.trim().to_lowercase();
            Ok(suggestions
                .iter()
                .filter(|path| path.to_lowercase().contains(&query))
                .cloned()
                .collect())
        })
        .with_formatter(&|input| {
            Path::new(input.trim())
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(input)
                .to_owned()
        })
        .with_validator(move |input: &str| {
            if input.trim().is_empty() {
                return Ok(Validation::Invalid(
                    "Escribe una ruta o elige una sugerencia.".into(),
                ));
            }
            let path = expand_path(input, home);
            if !has_extension(&path, extension) {
                return Ok(Validation::Invalid(
                    format!("Indica una ruta con extensión .{extension}.").into(),
                ));
            }
            if !path.is_file() {
                return Ok(Validation::Invalid(
                    "El archivo no existe o no es accesible.".into(),
                ));
            }
            Ok(Validation::Valid)
        })
        .prompt_skippable()?;
    input
        .map(|input| path::absolute(expand_path(&input, home)))
        .transpose()
        .map_err(Into::into)
}

fn configure_locations(
    home: &Path,
    config_path: &Path,
    preferences: &mut Preferences,
    mut restore: impl FnMut(PathBuf, PathBuf) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    loop {
        let volume = format!(
            "Cambiar carpeta de volúmenes ({})",
            preferences.volume_dir.display()
        );
        let options = vec![
            volume.as_str(),
            "Añadir carpeta de búsqueda",
            "Quitar carpeta de búsqueda",
            "Administrar volúmenes registrados",
            "Restaurar copia en el volumen actual",
            "Volver",
        ];
        let Some(action) = Select::new("Ubicaciones", options).raw_prompt_skippable()? else {
            return Ok(());
        };
        match action.index {
            0 => {
                let current = preferences.volume_dir.to_string_lossy();
                if let Some(path) =
                    ask_directory("Carpeta de volúmenes:", Some(&current), home, false)?
                {
                    create_directory(&path)?;
                    preferences
                        .volumes
                        .entry(preferences.volume_dir.clone())
                        .or_default();
                    preferences.volume_dir = path.canonicalize()?;
                    preferences
                        .volumes
                        .entry(preferences.volume_dir.clone())
                        .or_default();
                    preferences.save(config_path)?;
                }
            }
            1 => {
                if let Some(path) =
                    ask_directory("Carpeta de búsqueda para ISO y QCOW2:", None, home, true)?
                    && !preferences.image_dirs.contains(&path)
                {
                    preferences.image_dirs.push(path);
                    preferences.save(config_path)?;
                }
            }
            2 => {
                if preferences.image_dirs.is_empty() {
                    println!("No hay carpetas de búsqueda configuradas.");
                    continue;
                }
                let choices = preferences
                    .image_dirs
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect();
                if let Some(choice) =
                    Select::new("Quitar de la búsqueda:", choices).raw_prompt_skippable()?
                {
                    preferences.image_dirs.remove(choice.index);
                    preferences.save(config_path)?;
                }
            }
            3 => {
                let mut choices = vec!["Registrar volumen".to_owned()];
                choices.extend(preferences.volumes.iter().map(|(path, alias)| {
                    format!(
                        "{alias} {} · {}",
                        path.display(),
                        if path.is_dir() {
                            "disponible"
                        } else {
                            "desconectado"
                        }
                    )
                }));
                if let Some(choice) = Select::new("Volúmenes", choices).raw_prompt_skippable()? {
                    if choice.index == 0 {
                        if let Some(path) = ask_directory("Ruta del volumen", None, home, true)? {
                            let alias = Text::new("Alias").prompt_skippable()?;
                            if let Some(alias) = alias {
                                preferences.volumes.insert(path.canonicalize()?, alias);
                            }
                        }
                    } else {
                        let path = preferences
                            .volumes
                            .keys()
                            .nth(choice.index - 1)
                            .unwrap()
                            .clone();
                        let mut options = vec!["Volver"];
                        if path.is_dir() {
                            options.push("Usar por defecto");
                        }
                        if path != preferences.volume_dir {
                            options.push("Quitar del inventario");
                        }
                        match Select::new("Volumen", options).prompt_skippable()? {
                            Some("Usar por defecto") => {
                                preferences
                                    .volumes
                                    .entry(preferences.volume_dir.clone())
                                    .or_default();
                                preferences.volume_dir = path;
                            }
                            Some("Quitar del inventario") => {
                                preferences.volumes.remove(&path);
                            }
                            _ => continue,
                        }
                    }
                    preferences.save(config_path)?;
                }
            }
            4 => {
                if let Some(bundle) = ask_directory("Carpeta de la copia", None, home, true)? {
                    restore(bundle, preferences.volume_dir.clone())?;
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
    }
}

fn ask_directory(
    question: &str,
    default: Option<&str>,
    home: &Path,
    must_exist: bool,
) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let mut prompt = Text::new(question).with_validator(move |input: &str| {
        if input.trim().is_empty() {
            return Ok(Validation::Invalid("Indica una carpeta.".into()));
        }
        let path = expand_path(input, home);
        if !path.is_dir() && (must_exist || path.exists()) {
            return Ok(Validation::Invalid("Indica una carpeta válida.".into()));
        }
        Ok(Validation::Valid)
    });
    if let Some(default) = default {
        prompt = prompt.with_default(default);
    }
    let input = prompt.prompt_skippable()?;
    input
        .map(|input| path::absolute(expand_path(&input, home)))
        .transpose()
        .map_err(Into::into)
}

fn expand_path(input: &str, home: &Path) -> PathBuf {
    let input = input.trim();
    if input == "~" {
        return home.to_path_buf();
    }
    if let Some(relative_path) = input.strip_prefix("~/") {
        return home.join(relative_path.trim_start_matches('/'));
    }
    PathBuf::from(input)
}

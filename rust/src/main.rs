mod preferences;

use std::{
    collections::BTreeSet,
    env,
    error::Error,
    fs, io,
    path::{self, Path, PathBuf},
    process::ExitCode,
};

use inquire::{CustomType, InquireError, Select, Text, validator::Validation};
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
    let home =
        env::home_dir().ok_or_else(|| io::Error::other("No se encontró tu carpeta personal."))?;
    let config_path = Preferences::config_path(&home);
    let mut preferences = Preferences::load(&config_path, &home)?;

    loop {
        let action = Select::new(
            "¿Qué quieres hacer?",
            vec![
                "Configurar desde una ISO",
                "Usar un disco QCOW2",
                "Ubicaciones",
                "Salir",
            ],
        )
        .prompt_skippable()?;
        let kind = match action {
            Some("Configurar desde una ISO") => ImageKind::Iso,
            Some("Usar un disco QCOW2") => ImageKind::Qcow2,
            Some("Ubicaciones") => {
                configure_locations(&home, &config_path, &mut preferences)?;
                continue;
            }
            _ => return Ok(()),
        };
        if let Some(image) = choose_image(kind, &home, &preferences)? {
            run_form(kind, &image, &config_path, &mut preferences)?;
            return Ok(());
        }
    }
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
                    preferences.volume_dir = path;
                    preferences.save(config_path)?;
                }
            }
            1 => {
                if let Some(path) =
                    ask_directory("Carpeta de búsqueda para ISO y QCOW2:", None, home, true)?
                {
                    if !preferences.image_dirs.contains(&path) {
                        preferences.image_dirs.push(path);
                        preferences.save(config_path)?;
                    }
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

fn run_form(
    kind: ImageKind,
    image: &Path,
    config_path: &Path,
    preferences: &mut Preferences,
) -> Result<(), Box<dyn Error>> {
    let ram = ask_size("RAM (GiB):", 2)?;
    let disk = match kind {
        ImageKind::Iso => Some(ask_size("Tamaño del disco (GiB):", 20)?),
        ImageKind::Qcow2 => None,
    };
    let os = Select::new("Sistema operativo:", vec!["Linux", "Windows"]).prompt()?;

    println!("\nResumen de la configuración");
    match disk {
        Some(size) => {
            println!("  ISO:               {}", image.display());
            println!("  Disco nuevo:       {size} GiB");
            println!("  Carpeta destino:   {}", preferences.volume_dir.display());
        }
        None => println!("  Disco QCOW2:       {}", image.display()),
    }
    println!("  RAM:               {ram} GiB");
    println!("  Sistema operativo: {os}\n");

    let action = Select::new("¿Aceptar configuración?", vec!["Aceptar", "Cancelar"])
        .with_help_message("Usa ↑/↓ y presiona Enter.")
        .prompt_skippable()?;
    if action != Some("Aceptar") {
        println!("Formulario cancelado.");
        return Ok(());
    }

    if !image.is_file() {
        return Err(io::Error::other(format!(
            "El archivo {} ya no está disponible.",
            image.display()
        ))
        .into());
    }
    if disk.is_some() {
        create_directory(&preferences.volume_dir)?;
    }
    preferences.remember(image, kind.extension());
    preferences.save(config_path)?;
    println!("Configuración aceptada.");

    Ok(())
}

fn ask_size(message: &str, default: u32) -> Result<u32, InquireError> {
    CustomType::new(message)
        .with_default(default)
        .with_error_message("Ingresa un número entero mayor que cero.")
        .with_validator(|size: &u32| {
            if *size == 0 {
                return Ok(Validation::Invalid(
                    "El tamaño debe ser mayor que cero.".into(),
                ));
            }
            Ok(Validation::Valid)
        })
        .prompt()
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

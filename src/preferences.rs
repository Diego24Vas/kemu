use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub struct Preferences {
    pub image_dirs: Vec<PathBuf>,
    pub volume_dir: PathBuf,
    #[serde(default)]
    pub volumes: std::collections::BTreeMap<PathBuf, String>,
    pub recent_files: Vec<PathBuf>,
}

impl Preferences {
    pub fn config_path(home: &Path) -> PathBuf {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("kemu/preferencias.json")
    }

    pub fn load(config_path: &Path, home: &Path) -> io::Result<Self> {
        match fs::File::open(config_path) {
            Ok(file) => serde_json::from_reader(io::BufReader::new(file)).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", config_path.display()),
                )
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let base = home.join("kemu");
                let image_dir = base.join("ISO");
                let volume_dir = base.join("vms");
                create_directory(&image_dir)?;
                create_directory(&volume_dir)?;
                let preferences = Self {
                    image_dirs: vec![image_dir],
                    volume_dir,
                    volumes: Default::default(),
                    recent_files: Vec::new(),
                };
                preferences.save(config_path)?;
                Ok(preferences)
            }
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, config_path: &Path) -> io::Result<()> {
        let directory = config_path
            .parent()
            .expect("ruta de preferencias con directorio");
        create_directory(directory)?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(temporary.as_file_mut(), self)?;
        temporary.persist(config_path)?;
        Ok(())
    }

    pub fn remember(&mut self, path: &Path, extension: &str) {
        self.recent_files.retain(|recent| recent != path);
        self.recent_files.insert(0, path.to_path_buf());

        let mut count = 0;
        self.recent_files.retain(|recent| {
            if has_extension(recent, extension) {
                count += 1;
                return count <= 10;
            }
            true
        });
    }
}

pub fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

pub fn create_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("No se pudo crear {}: {error}", path.display()),
        )
    })
}

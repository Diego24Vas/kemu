use serde::Deserialize;
use std::{error::Error, fs, process::Command};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const REPO: &str = "Diego24Vas/kemu";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/Diego24Vas/kemu/releases";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}

pub struct Update {
    pub tag: String,
    filename: &'static str,
    digest: String,
}

fn version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

fn curl(seconds: &str) -> Command {
    let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    cmd.args([
        "--disable",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "4",
        "--max-time",
        seconds,
    ]);
    cmd
}

fn github_api(path: &str) -> Result<Option<Vec<u8>>> {
    let output = curl("8")
        .args(["--write-out", "%{http_code}", "--max-filesize", "8388608"])
        .arg(format!("https://api.github.com/repos/{REPO}/{path}"))
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "No se pudo consultar GitHub. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let split = output
        .stdout
        .len()
        .checked_sub(3)
        .ok_or("Respuesta incompleta de GitHub")?;
    let (body, status) = output.stdout.split_at(split);
    match status {
        b"200" => Ok(Some(body.to_vec())),
        b"404" => Ok(None),
        b"429" => Err("GitHub limitó temporalmente las consultas. Vuelve a ejecutar kemu update más tarde.".into()),
        b"403" if serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value["message"].as_str().map(str::to_ascii_lowercase))
            .is_some_and(|message| message.contains("rate limit")) =>
        {
            Err("Se alcanzó el límite temporal de consultas a GitHub. Vuelve a ejecutar kemu update más tarde.".into())
        }
        _ => Err(format!(
            "GitHub respondió con HTTP {}",
            String::from_utf8_lossy(status)
        )
        .into()),
    }
}

fn latest_public_tag() -> Result<Option<String>> {
    // The public release redirect doesn't consume the REST API quota.
    let output = curl("8")
        .args([
            "--head",
            "--output",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            "--write-out",
            "%{http_code} %{url_effective}",
        ])
        .arg(format!("{RELEASES}/latest"))
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "No se pudo consultar la página de versiones de GitHub. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let response = std::str::from_utf8(&output.stdout)?;
    let (status, url) = response
        .split_once(' ')
        .ok_or("Respuesta incompleta de GitHub")?;
    if status == "404" || status == "200" && url == RELEASES {
        return Ok(None);
    }
    if status != "200" {
        return Err(format!("La página de versiones de GitHub respondió con HTTP {status}").into());
    }
    Ok(url
        .strip_prefix(&format!("{RELEASES}/tag/"))
        .map(str::to_owned))
}

pub fn available() -> Result<Option<Update>> {
    let filename = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "kemu-linux-x86_64",
        ("windows", "x86_64") => "kemu-windows-x86_64.exe",
        _ => return Err("La actualización automática requiere Linux o Windows x86-64.".into()),
    };
    let Some(public_tag) = latest_public_tag()? else {
        return Ok(None);
    };
    let Some(candidate) = public_tag.strip_prefix('v').and_then(version) else {
        return Ok(None);
    };
    if candidate <= version(CURRENT).ok_or("Versión instalada inválida")? {
        return Ok(None);
    }
    // Construct the tag from its numeric components before using it in URLs.
    let (major, minor, patch) = candidate;
    let tag = format!("v{major}.{minor}.{patch}");
    if tag != public_tag {
        return Ok(None);
    }
    let Some(body) = github_api(&format!("releases/tags/{tag}"))? else {
        return Ok(None);
    };
    let release: Release = serde_json::from_slice(&body)?;
    if release.tag_name != tag {
        return Ok(None);
    }
    let Some(digest) = release
        .assets
        .into_iter()
        .find(|asset| asset.name == filename)
        .and_then(|asset| asset.digest)
        .and_then(|digest| digest.strip_prefix("sha256:").map(str::to_owned))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
    else {
        return Ok(None);
    };

    let Some(comparison) = github_api(&format!("compare/{tag}...main?per_page=1"))? else {
        return Ok(None);
    };
    let comparison: serde_json::Value = serde_json::from_slice(&comparison)?;
    if !matches!(comparison["status"].as_str(), Some("ahead" | "identical")) {
        return Ok(None);
    }
    Ok(Some(Update {
        tag,
        filename,
        digest,
    }))
}

pub fn install() -> Result<()> {
    let Some(update) = available()? else {
        println!("Kemu {CURRENT}. No hay una actualización publicada desde main para este equipo.");
        return Ok(());
    };
    let exe = std::env::current_exe()?.canonicalize()?;
    let dir = exe
        .parent()
        .ok_or("No se encontró la carpeta del ejecutable")?;
    let staging = tempfile::tempdir_in(dir)?;
    let download = staging.path().join(update.filename);
    println!("Descargando Kemu {}…", update.tag);
    let output = curl("120")
        .args(["--fail", "--max-filesize", "67108864", "--output"])
        .arg(&download)
        .arg(format!(
            "https://github.com/{REPO}/releases/download/{}/{}",
            update.tag, update.filename
        ))
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "Falló la descarga. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let file = fs::File::open(&download)?;
    if !crate::backup::checksum(file)?.eq_ignore_ascii_case(&update.digest) {
        return Err(
            "La descarga no coincide con su SHA-256. Se conserva la versión instalada.".into(),
        );
    }
    fs::set_permissions(&download, fs::metadata(&exe)?.permissions())?;

    #[cfg(unix)]
    fs::rename(&download, &exe)?;

    #[cfg(windows)]
    {
        // Windows allows moving a running executable, but cannot overwrite it in place.
        let backup = staging.path().join("kemu-anterior.exe");
        fs::rename(&exe, &backup)?;
        if let Err(error) = fs::rename(&download, &exe) {
            if let Err(restore) = fs::rename(&backup, &exe) {
                let retained = staging.keep();
                return Err(format!("No se pudo instalar ni restaurar el ejecutable ({error}, {restore}). Copia anterior en {}", retained.join("kemu-anterior.exe").display()).into());
            }
            return Err(error.into());
        }
    }
    println!(
        "Kemu se actualizó a {}. Vuelve a abrirlo para usar la nueva versión.",
        update.tag
    );
    Ok(())
}

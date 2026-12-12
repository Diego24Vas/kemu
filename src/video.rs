use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::Command;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Video {
    #[default]
    Auto,
    Vga,
    Qxl,
    Virtio,
    VirtioGl,
}

impl Video {
    pub(crate) const OPTIONS: [Self; 5] = [
        Self::Auto,
        Self::Vga,
        Self::Qxl,
        Self::Virtio,
        Self::VirtioGl,
    ];
    const GTK_FIT: &str = "gtk,zoom-to-fit=on";
    const GTK_GL_FIT: &str = "gtk,gl=on,zoom-to-fit=on";
    pub(crate) const GTK_CLIPBOARD: &str = "gtk,zoom-to-fit=on,clipboard=on";
    const GTK_GL_CLIPBOARD: &str = "gtk,gl=on,zoom-to-fit=on,clipboard=on";
    const SDL_GL: &str = "sdl,gl=on";

    pub(crate) fn from_config(cfg: &Value) -> Result<Self, String> {
        if cfg["video"].is_null() {
            return Ok(Self::default());
        }
        serde_json::from_value(cfg["video"].clone())
            .map_err(|error| format!("Configuración de video inválida: {error}"))
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automático",
            Self::Vga => "VGA estándar",
            Self::Qxl => "QXL (2D)",
            Self::Virtio => "VirtIO (2D)",
            Self::VirtioGl => "VirtIO (OpenGL)",
        }
    }

    pub(crate) fn select_display(
        self,
        program: &str,
        clipboard: bool,
    ) -> std::io::Result<Option<&'static str>> {
        let probe = |display: &str| {
            Command::new(program)
                .args(["-display", display, "-chardev", "help"])
                .output()
        };
        let gl = matches!(self, Self::VirtioGl);
        let gtk = match (gl, clipboard) {
            (true, true) => Self::GTK_GL_CLIPBOARD,
            (true, false) => Self::GTK_GL_FIT,
            (false, true) => Self::GTK_CLIPBOARD,
            (false, false) => Self::GTK_FIT,
        };
        // For plain GTK with clipboard, check_clipboard already probes this display.
        if clipboard && !gl {
            return Ok(Some(gtk));
        }
        let result = probe(gtk)?;
        if result.status.success() {
            return Ok(Some(gtk));
        }
        if clipboard {
            return Err(std::io::Error::other(format!(
                "VirtIO OpenGL con portapapeles requiere GTK con OpenGL. {}",
                String::from_utf8_lossy(&result.stderr).trim()
            )));
        }
        if !gl {
            return Ok(None);
        }
        let result = probe(Self::SDL_GL)?;
        if !result.status.success() {
            return Err(std::io::Error::other(format!(
                "VirtIO OpenGL requiere GTK o SDL con OpenGL. {}",
                String::from_utf8_lossy(&result.stderr).trim()
            )));
        }
        Ok(Some(Self::SDL_GL))
    }

    pub(crate) fn configure(self, cmd: &mut Command, display: Option<&str>) {
        let device = match self {
            Self::Auto => None,
            Self::Vga => Some("VGA"),
            Self::Qxl => Some("qxl-vga"),
            Self::Virtio => Some("virtio-vga"),
            Self::VirtioGl => Some("virtio-vga-gl"),
        };
        if let Some(device) = device {
            cmd.args(["-vga", "none", "-device", device]);
        }
        if let Some(display) = display {
            cmd.args(["-display", display]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn applies_the_saved_qxl_profile_and_keeps_legacy_defaults() {
        let mut cmd = Command::new("qemu-system-x86_64");
        Video::from_config(&json!({}))
            .unwrap()
            .configure(&mut cmd, None);
        assert_eq!(cmd.get_args().len(), 0);
        Video::from_config(&json!({"video": "qxl"}))
            .unwrap()
            .configure(&mut cmd, None);
        assert!(cmd.get_args().eq(["-vga", "none", "-device", "qxl-vga"]));
    }

    #[test]
    fn combines_opengl_and_clipboard_in_one_display() {
        let mut cmd = Command::new("qemu-system-x86_64");
        Video::VirtioGl.configure(&mut cmd, Some(Video::GTK_GL_CLIPBOARD));
        assert!(cmd.get_args().eq([
            "-vga",
            "none",
            "-device",
            "virtio-vga-gl",
            "-display",
            "gtk,gl=on,zoom-to-fit=on,clipboard=on",
        ]));
    }
    #[test]
    fn fits_the_window_without_changing_the_saved_adapter() {
        let mut cmd = Command::new("qemu-system-x86_64");
        Video::Virtio.configure(&mut cmd, Some(Video::GTK_FIT));
        assert!(cmd.get_args().eq([
            "-vga",
            "none",
            "-device",
            "virtio-vga",
            "-display",
            "gtk,zoom-to-fit=on",
        ]));
    }
}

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
    pub(crate) const GTK_CLIPBOARD: &str = "gtk,clipboard=on";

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

    pub(crate) fn check(self, program: &str, clipboard: bool) -> std::io::Result<()> {
        if let Self::VirtioGl = self {
            let display = self.display(clipboard).unwrap();
            let output = Command::new(program)
                .args(["-display", display, "-chardev", "help"])
                .output()?;
            if !output.status.success() {
                let detail = String::from_utf8_lossy(&output.stderr);
                return Err(std::io::Error::other(format!(
                    "VirtIO OpenGL requiere QEMU con {display}. {}",
                    detail.trim()
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn configure(self, cmd: &mut Command, clipboard: bool) {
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
        if let Some(display) = self.display(clipboard) {
            cmd.args(["-display", display]);
        }
    }

    fn display(self, clipboard: bool) -> Option<&'static str> {
        match (self, clipboard) {
            (Self::VirtioGl, true) => Some("gtk,gl=on,clipboard=on"),
            (Self::VirtioGl, false) => Some("sdl,gl=on"),
            (_, true) => Some(Self::GTK_CLIPBOARD),
            (_, false) => None,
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
            .configure(&mut cmd, false);
        assert_eq!(cmd.get_args().len(), 0);
        Video::from_config(&json!({"video": "qxl"}))
            .unwrap()
            .configure(&mut cmd, false);
        assert!(cmd.get_args().eq(["-vga", "none", "-device", "qxl-vga"]));
    }

    #[test]
    fn combines_opengl_and_clipboard_in_one_display() {
        let mut cmd = Command::new("qemu-system-x86_64");
        Video::VirtioGl.configure(&mut cmd, true);
        assert!(cmd.get_args().eq([
            "-vga",
            "none",
            "-device",
            "virtio-vga-gl",
            "-display",
            "gtk,gl=on,clipboard=on",
        ]));
    }
}

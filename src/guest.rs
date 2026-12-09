use serde_json::Value;
use std::path::Path;

pub struct Guest {
    pub name: &'static str,
    pub icon: &'static str,
    aliases: &'static [&'static str],
}

macro_rules! guest {
    ($name:literal, $icon:literal $(, $alias:literal)*) => {
        Guest { name: $name, icon: $icon, aliases: &[$($alias),*] }
    };
}

// Glyphs from the Nerd Fonts Font Logos and Font Awesome collections.
pub static OPTIONS: &[Guest] = &[
    guest!("Linux", "\u{f31a}"),
    guest!(
        "Windows", "\u{f17a}", "windows", "win10", "win11", "win7", "win8"
    ),
    guest!("Arch Linux", "\u{f303}", "archlinux", "arch"),
    guest!("Linux Mint", "\u{f30e}", "linuxmint", "mint"),
    guest!(
        "Ubuntu", "\u{f31b}", "ubuntu", "kubuntu", "xubuntu", "lubuntu"
    ),
    guest!("Debian", "\u{f306}", "debian"),
    guest!("Fedora", "\u{f30a}", "fedora"),
    guest!("openSUSE", "\u{f314}", "opensuse"),
    guest!("Manjaro", "\u{f312}", "manjaro"),
    guest!("Pop!_OS", "\u{f32a}", "pop"),
    guest!("Kali Linux", "\u{f327}", "kali"),
    guest!("Rocky Linux", "\u{f32b}", "rocky"),
    guest!("AlmaLinux", "\u{f31d}", "almalinux"),
    guest!("CentOS", "\u{f304}", "centos"),
    guest!("Red Hat Enterprise Linux", "\u{f316}", "rhel", "redhat"),
];

pub fn detect(path: &Path) -> &'static Guest {
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    OPTIONS
        .iter()
        .find(|g| {
            g.aliases.iter().any(|alias| {
                name.split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|word| {
                        word.strip_prefix(alias).is_some_and(|rest| {
                            rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit())
                        })
                    })
            })
        })
        .unwrap_or(&OPTIONS[0])
}

pub fn configured(cfg: &Value, path: &Path) -> &'static Guest {
    if cfg["guest"] == "Windows"
        || (cfg["guest"].is_null()
            && path.parent().and_then(Path::file_name) == Some("windows".as_ref()))
    {
        return &OPTIONS[1];
    }
    if let Some(name) = cfg["distro"].as_str() {
        return OPTIONS
            .iter()
            .find(|g| g.name == name && g.name != "Windows")
            .unwrap_or(&OPTIONS[0]);
    }
    let inferred = detect(path);
    if inferred.name == "Windows" && cfg["guest"] == "Linux" {
        &OPTIONS[0]
    } else {
        inferred
    }
}

impl Guest {
    const AGENT_START: &str = "sudo systemctl start qemu-guest-agent";

    pub fn agent_install_steps(&self) -> [&'static str; 2] {
        if self.name == "Windows" {
            return [
                "Monta el ISO oficial virtio-win en Windows e instala el controlador VirtIO Serial.",
                "Ejecuta guest-agent/qemu-ga-x86_64.msi como administrador.",
            ];
        }
        [
            self.agent_install_command().unwrap_or(
                "Instala qemu-guest-agent con el gestor de paquetes de tu distribución.",
            ),
            Self::AGENT_START,
        ]
    }

    pub fn agent_install_command(&self) -> Option<&'static str> {
        Some(match self.name {
            "Arch Linux" | "Manjaro" => "sudo pacman -S qemu-guest-agent",
            "Ubuntu" | "Debian" | "Linux Mint" | "Pop!_OS" | "Kali Linux" => {
                "sudo apt install qemu-guest-agent"
            }
            "Fedora" | "Rocky Linux" | "AlmaLinux" | "CentOS" | "Red Hat Enterprise Linux" => {
                "sudo dnf install qemu-guest-agent"
            }
            "openSUSE" => "sudo zypper install qemu-guest-agent",
            _ => return None,
        })
    }

    pub fn agent_setup_command(&self) -> Option<String> {
        self.agent_install_command()
            .map(|install| format!("{install} && {}", Self::AGENT_START))
    }

    pub fn save(&self, cfg: &mut Value) {
        if self.name == "Windows" {
            cfg["guest"] = "Windows".into();
            cfg.as_object_mut().unwrap().remove("distro");
        } else {
            cfg["guest"] = "Linux".into();
            cfg["distro"] = self.name.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn identifies_media_by_filename() {
        for (file, expected) in [
            ("archlinux-2026.12.01-x86_64.iso", "Arch Linux"),
            ("Win11_24H2_Spanish.iso", "Windows"),
            ("Fedora-Workstation-Live.iso", "Fedora"),
            ("ubuntu/custom.iso", "Linux"),
            ("research.qcow2", "Linux"),
        ] {
            assert_eq!(detect(Path::new(file)).name, expected);
        }
    }

    #[test]
    fn manual_selection_overrides_name_and_survives_reload() {
        let path = Path::new("archlinux.qcow2");
        let mut cfg = json!({});
        for guest in OPTIONS {
            guest.save(&mut cfg);
            assert_eq!(configured(&cfg, path).name, guest.name);
        }
    }
}

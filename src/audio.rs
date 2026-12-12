use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io, process::Command};

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Audio {
    #[default]
    Disabled,
    Silent,
    Playback,
    Direct,
    #[serde(rename = "pipewire")]
    PipeWire,
}

const PLAYBACK_DRIVER: &str = if cfg!(target_os = "linux") {
    "pa"
} else {
    "sdl"
};
const PLAYBACK_BACKEND: &str = if cfg!(target_os = "linux") {
    "pa,id=kemu-audio,out.frequency=48000,out.latency=80000"
} else {
    "sdl,id=kemu-audio,out.frequency=48000"
};

const DIRECT_BACKEND: &str = "pa,id=kemu-audio,timer-period=2000,out.fixed-settings=off,out.mixing-engine=off,out.latency=80000";

const PIPEWIRE_BACKEND: &str = "pipewire,id=kemu-audio,timer-period=2000,out.frequency=48000,out.latency=80000,out.stream-name=Kemu Intel HD Audio";

impl Audio {
    pub(crate) const OPTIONS: &'static [Self] = if cfg!(target_os = "linux") {
        &[
            Self::Disabled,
            Self::Silent,
            Self::Playback,
            Self::Direct,
            Self::PipeWire,
        ]
    } else {
        &[Self::Disabled, Self::Silent, Self::Playback]
    };

    pub(crate) fn for_guest(cfg: &Value, guest: &str) -> Result<Self, String> {
        if guest == "Windows" {
            return Ok(Self::Disabled);
        }
        if cfg["audio"].is_null() {
            return Ok(if cfg["silent_audio"] == true {
                Self::Silent
            } else {
                Self::Disabled
            });
        }
        serde_json::from_value(cfg["audio"].clone())
            .map_err(|error| format!("Configuración de audio inválida: {error}"))
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Desactivado",
            Self::Silent => "Silenciado",
            Self::Playback => "Intel HD Audio",
            Self::Direct => "Intel HD directo",
            Self::PipeWire => "PipeWire",
        }
    }

    pub(crate) fn check(self, program: &str) -> io::Result<()> {
        let driver = match self {
            Self::Playback => PLAYBACK_DRIVER,
            Self::Direct => "pa",
            Self::PipeWire => "pipewire",
            _ => return Ok(()),
        };
        {
            let output = Command::new(program).args(["-audiodev", "help"]).output()?;
            let drivers = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || !drivers.lines().any(|line| line.trim() == driver) {
                return Err(io::Error::other(format!(
                    "Intel HD Audio requiere una compilación de QEMU con salida de audio {driver}."
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn configure(self, cmd: &mut Command) {
        let backend = match self {
            Self::Disabled => return,
            Self::Silent => "none,id=kemu-audio",
            Self::Playback => PLAYBACK_BACKEND,
            Self::Direct => DIRECT_BACKEND,
            Self::PipeWire => PIPEWIRE_BACKEND,
        };
        cmd.args([
            "-audiodev",
            backend,
            "-device",
            "intel-hda",
            "-device",
            "hda-output,audiodev=kemu-audio",
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_silent_playback_compatibility_and_the_guest_device() {
        let arguments = |config| {
            let mut cmd = Command::new("qemu-system-x86_64");
            Audio::for_guest(&config, "Linux")
                .unwrap()
                .configure(&mut cmd);
            cmd.get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert!(arguments(json!({})).is_empty());
        let silent = arguments(json!({"silent_audio": true}));
        let enabled = arguments(json!({"audio": "playback", "silent_audio": true}));
        assert_eq!(silent[1], "none,id=kemu-audio");
        assert_eq!(enabled[1], PLAYBACK_BACKEND);
        assert_eq!(silent[2..], enabled[2..]);
        let direct = arguments(json!({"audio": "direct"}));
        assert_eq!(direct[1], DIRECT_BACKEND);
        assert_eq!(silent[2..], direct[2..]);
        let pipewire = arguments(json!({"audio": "pipewire"}));
        assert_eq!(pipewire[1], PIPEWIRE_BACKEND);
        assert_eq!(silent[2..], pipewire[2..]);
    }
    #[test]
    fn windows_launch_ignores_saved_audio_profiles() {
        for config in [
            json!({"silent_audio": true}),
            json!({"audio": "silent"}),
            json!({"audio": "playback"}),
            json!({"audio": "direct"}),
            json!({"audio": "pipewire"}),
            json!({"audio": "invalid"}),
        ] {
            let audio = Audio::for_guest(&config, "Windows").unwrap();
            audio.check("qemu-not-installed").unwrap();
            let mut cmd = Command::new("qemu-system-x86_64");
            audio.configure(&mut cmd);
            assert_eq!(cmd.get_args().len(), 0);
        }
    }
}

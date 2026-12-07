use std::{fs, process::Command};

#[test]
fn reads_python_inventory_without_rewriting_it() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("kemu/windows");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("vieja.qcow2"), []).unwrap();
    let config = dir.join("vieja.json");
    let original = r#"{"ram":"4G","cpu":"2","tipo_conexion":"NAT (Recomendado)"}"#;
    fs::write(&config, original).unwrap();
    for args in [vec!["list"], vec!["show", "vieja"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_kemu"))
            .args(args)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert!(String::from_utf8_lossy(&output.stdout).contains("vieja.qcow2"));
    }
    assert_eq!(fs::read_to_string(config).unwrap(), original);
}

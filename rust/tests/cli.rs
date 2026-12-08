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

#[test]
#[ignore = "requiere QEMU y qemu-img"]
fn verifies_restores_and_detects_changed_hardware() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("kemu/vms");
    let volume = home.path().join("segundo");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir(&volume).unwrap();
    let disk = dir.join("lab.qcow2");
    assert!(
        Command::new("qemu-img")
            .args(["create", "-q", "-f", "qcow2"])
            .arg(&disk)
            .arg("8M")
            .status()
            .unwrap()
            .success()
    );
    let iso = home.path().join("medio.iso");
    fs::write(&iso, b"medio").unwrap();
    fs::write(
        disk.with_extension("json"),
        serde_json::json!({"installation_iso":iso}).to_string(),
    )
    .unwrap();
    let bundle = home.path().join("copia");
    let hardware = dir.join(".kemu-locks/lab.qcow2.session/hardware");
    fs::create_dir_all(&hardware).unwrap();
    fs::write(hardware.join("vars"), b"abcd").unwrap();
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_kemu"))
            .args(args)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .output()
            .unwrap();
        (
            result.status.success(),
            String::from_utf8(result.stdout).unwrap(),
        )
    };
    let copy = bundle.to_str().unwrap();
    let dest = volume.to_str().unwrap();
    assert!(run(&["export", "lab", copy]).0);
    let verify = || run(&["verify", copy, dest]);
    let (ok, text) = verify();
    assert!(ok, "{text}");
    assert_eq!(text.lines().count(), 3);
    fs::write(bundle.join("hardware/vars"), b"dcba").unwrap();
    let (ok, text) = verify();
    assert!(!ok && text.contains("hardware/vars"), "{text}");
    assert!(!run(&["restore", copy, dest]).0);
    assert!(!volume.join("lab.qcow2").exists() && !volume.join("lab.json").exists());
    fs::write(bundle.join("hardware/vars"), b"abcd").unwrap();
    assert!(run(&["restore", copy, dest]).0);
    assert_eq!(run(&["list"]).1.lines().count(), 2);
    assert!(!run(&["doctor", "lab", "--json"]).0);
    let (ok, text) = run(&["doctor", disk.to_str().unwrap(), "--json"]);
    let rows: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(ok && rows.is_array(), "{text}");
    assert!(verify().1.contains("Destino ocupado"));
    let path = bundle.join("backup.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    m["config"]["cpu"] = 2.into();
    fs::write(&path, m.to_string()).unwrap();
    assert!(verify().1.contains("Manifiesto alterado"));
    let m = m.as_object_mut().unwrap();
    m.remove("manifest_sha256");
    m.remove("files");
    m.insert("version".into(), 1.into());
    fs::write(&path, serde_json::to_vec(m).unwrap()).unwrap();
    assert!(verify().1.contains("sin sumas de origen"));
    assert!(
        run(&[
            "restore",
            copy,
            home.path().join("legado").to_str().unwrap()
        ])
        .0
    );
}

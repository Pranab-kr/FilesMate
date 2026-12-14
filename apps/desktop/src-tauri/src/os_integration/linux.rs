use std::{
    fs,
    io::{self, Write},
    path::Path,
};
const START: &str = "<!-- FilesMate actions begin -->";
const END: &str = "<!-- FilesMate actions end -->";

fn thunar(xml: &str, exe: &str, enabled: bool) -> io::Result<String> {
    let mut output = xml.to_owned();
    match (xml.find(START), xml.find(END)) {
        (Some(a), Some(b))
            if a < b && xml.matches(START).count() == 1 && xml.matches(END).count() == 1 =>
        {
            output.replace_range(a..b + END.len(), "")
        }
        (None, None) => {}
        _ => return Err(io::Error::other("Ambiguous FilesMate block in uca.xml")),
    }
    if enabled {
        let pos = output
            .rfind("</actions>")
            .ok_or_else(|| io::Error::other("Invalid Thunar uca.xml"))?;
        let mut block = String::from(START);
        for (key, label) in super::ACTIONS {
            block.push_str(
                &include_str!("../../../../../packaging/linux/thunar.xml.in")
                    .replace("@LABEL@", label)
                    .replace("@ACTION@", key)
                    .replace("@EXE@", &quick_xml::escape::escape(exe)),
            );
        }
        block.push_str(END);
        output.insert_str(pos, &block);
    }
    let mut reader = quick_xml::Reader::from_str(&output);
    loop {
        match reader.read_event().map_err(io::Error::other)? {
            quick_xml::events::Event::Eof => break,
            quick_xml::events::Event::DocType(_) => {
                return Err(io::Error::other("Unsupported uca.xml declaration"));
            }
            _ => {}
        }
    }
    Ok(output)
}
fn install(path: &Path, content: &str, enabled: bool, shared: bool) -> io::Result<()> {
    if path.is_symlink() {
        return Err(io::Error::other("Refusing to replace a symlink."));
    }
    if path.try_exists()? {
        if !shared
            && !fs::read_to_string(path)?
                .lines()
                .any(|line| line == "# FilesMate managed action")
        {
            return Err(io::Error::other(format!(
                "Unmanaged file: {}",
                path.display()
            )));
        }
        if !enabled && !shared {
            return fs::remove_file(path);
        }
    } else if !enabled {
        return Ok(());
    }
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut stage = tempfile::NamedTempFile::new_in(dir)?;
    stage.write_all(content.as_bytes())?;
    #[cfg(unix)]
    if !shared {
        use std::os::unix::fs::PermissionsExt;
        stage
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    stage.as_file().sync_all()?;
    stage.persist(path).map_err(|e| e.error)?;
    Ok(())
}
fn apply(manager: &str, enabled: bool, data: &Path, config: &Path, exe: &str) -> io::Result<()> {
    if exe.contains(['\n', '\r', '%']) {
        return Err(io::Error::other("Unsupported executable path."));
    }
    let quoted = format!("'{}'", exe.replace('\'', "'\\''"));
    match manager {
        "nautilus" => {
            let retired = data.join("nautilus/scripts/FilesMate/Ask FilesMate");
            let expected = include_str!("../../../../../packaging/linux/nautilus.sh.in")
                .replace("@ACTION@", "ask")
                .replace("@EXE@", &quoted);
            if !retired.is_symlink() && fs::read_to_string(&retired).is_ok_and(|s| s == expected) {
                fs::remove_file(retired)?;
            }
            for (key, label) in super::ACTIONS {
                let script = include_str!("../../../../../packaging/linux/nautilus.sh.in")
                    .replace("@ACTION@", key)
                    .replace("@EXE@", &quoted);
                install(
                    &data.join("nautilus/scripts/FilesMate").join(label),
                    &script,
                    enabled,
                    false,
                )?;
            }
            Ok(())
        }
        "dolphin" => {
            let escaped = exe
                .replace('\\', r"\\\\")
                .replace('"', r#"\\\""#)
                .replace('$', r"\\$")
                .replace('`', r"\\`");
            let text = include_str!("../../../../../packaging/linux/filesmate.desktop.in")
                .replace("@EXE@", &format!("\"{escaped}\""));
            install(
                &data.join("kio/servicemenus/filesmate.desktop"),
                &text,
                enabled,
                false,
            )
        }
        "thunar" => {
            let path = config.join("Thunar/uca.xml");
            let xml = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => "<actions></actions>".into(),
                Err(e) => return Err(e),
            };
            let text = thunar(&xml, &quoted, enabled)?;
            if text != xml {
                if path.is_symlink() {
                    return Err(io::Error::other("Refusing to replace a symlink."));
                }
                if path.try_exists()? {
                    let mut backup = tempfile::Builder::new()
                        .prefix("uca.xml.filesmate-backup-")
                        .tempfile_in(path.parent().unwrap())?;
                    backup.write_all(xml.as_bytes())?;
                    backup.as_file().sync_all()?;
                    backup.keep().map_err(|e| e.error)?;
                }
                install(&path, &text, enabled, true)?;
            }
            Ok(())
        }
        _ => Err(io::Error::other("Unknown file manager")),
    }
}
#[cfg(target_os = "linux")]
pub fn configure(manager: &str, enabled: bool) -> io::Result<()> {
    use std::{env, path::PathBuf};
    if Path::new("/.flatpak-info").exists() {
        return Err(io::Error::other(
            "Use a native installation to manage host file menus.",
        ));
    }
    let home =
        PathBuf::from(env::var_os("HOME").ok_or_else(|| io::Error::other("Missing home folder"))?);
    let xdg = |key: &str, default: &str| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(default))
    };
    let exe = env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .unwrap_or(env::current_exe()?);
    apply(
        manager,
        enabled,
        &xdg("XDG_DATA_HOME", ".local/share"),
        &xdg("XDG_CONFIG_HOME", ".config"),
        exe.to_str()
            .ok_or_else(|| io::Error::other("Invalid executable path"))?,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reversible_menus_preserve_existing_thunar_actions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uca = root.join("Thunar/uca.xml");
        fs::create_dir(root.join("Thunar")).unwrap();
        let original = "<actions><action><name>Mine</name></action></actions>";
        fs::write(&uca, original).unwrap();
        for manager in ["thunar", "dolphin", "nautilus"] {
            let change = |enabled| {
                apply(manager, enabled, root, root, "/opt/Files & Stuff/FilesMate").unwrap()
            };
            change(true);
            change(true);
            let path = root.join(match manager {
                "thunar" => "Thunar/uca.xml",
                "dolphin" => "kio/servicemenus/filesmate.desktop",
                _ => "nautilus/scripts/FilesMate/Smart Rename",
            });
            assert_eq!(
                fs::read_to_string(&path)
                    .unwrap()
                    .matches("--smart-rename")
                    .count(),
                1
            );
            change(false);
            if manager == "thunar" {
                assert_eq!(fs::read_to_string(&uca).unwrap(), original);
            } else {
                assert!(!path.exists());
            }
        }
    }
}

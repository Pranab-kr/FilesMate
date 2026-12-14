use std::io::{self, ErrorKind};
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

pub fn configure(manager: &str, enabled: bool) -> io::Result<()> {
    if manager != "explorer" {
        return Err(io::Error::other("Select Explorer."));
    }
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid application path"))?;
    let user = RegKey::predef(HKEY_CURRENT_USER);
    for class in ["*", "Directory"] {
        // Remove the retired verb only when it belongs to this installation.
        let old = format!(r"Software\Classes\{class}\shell\FilesMate.ask");
        if let Ok(command) = user.open_subkey(format!(r"{old}\command"))
            && command.get_value::<String, _>("").ok() == Some(format!("\"{exe}\" --ask \"%1\""))
        {
            drop(command);
            user.delete_subkey_all(old)?;
        }
        for (key, label) in super::ACTIONS {
            let path = format!(r"Software\Classes\{class}\shell\FilesMate.{key}");
            let expected = format!("\"{exe}\" --{key} \"%1\"");
            match user.open_subkey(&path) {
                Ok(verb) => {
                    let current: String = verb.open_subkey("command")?.get_value("")?;
                    if current != expected {
                        return Err(io::Error::other(
                            "Another installation owns this Explorer action.",
                        ));
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    if !enabled {
                        continue;
                    }
                }
                Err(e) => return Err(e),
            }
            if enabled {
                let (verb, _) = user.create_subkey(&path)?;
                verb.set_value("", &label)?;
                verb.set_value("Icon", &format!("\"{exe}\",0"))?;
                verb.set_value("MultiSelectModel", &"Document")?;
                let (command, _) = verb.create_subkey("command")?;
                command.set_value("", &expected)?;
            } else if let Err(e) = user.delete_subkey_all(&path)
                && e.kind() != ErrorKind::NotFound
            {
                return Err(e);
            }
        }
    }
    Ok(())
}

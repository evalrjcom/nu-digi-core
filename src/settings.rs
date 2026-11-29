//! Small persistent user settings (`key=value` lines) in the platform config folder.
//!
//! Writes go to a temporary file that replaces the old one, so a crash never leaves a
//! half-written settings file. Unknown or malformed lines are ignored when reading.

use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

/// Upper bound on the settings file; anything larger is not ours and is ignored.
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Default)]
pub struct Settings {
    path: Option<PathBuf>,
    values: BTreeMap<String, String>,
}

fn config_dir() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        return var("APPDATA").map(|dir| dir.join(crate::edition::current().folder));
    }
    if cfg!(target_os = "macos") {
        return var("HOME").map(|home| {
            home.join("Library/Application Support")
                .join(crate::edition::current().folder)
        });
    }
    var("XDG_CONFIG_HOME")
        .or_else(|| var("HOME").map(|home| home.join(".config")))
        .map(|dir| dir.join(crate::edition::current().slug))
}

/// Keys and values are single lines; `=` is allowed in values but not in keys.
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

impl Settings {
    pub fn load() -> Self {
        let path = config_dir().map(|dir| dir.join("settings.txt"));
        let mut settings = Self {
            values: BTreeMap::new(),
            path: path.clone(),
        };
        if let Some(path) = path {
            settings.read(&path);
        }
        settings
    }

    fn read(&mut self, path: &Path) {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if meta.len() > MAX_BYTES {
            return;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        for line in text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                self.values.insert(key.to_owned(), value.to_owned());
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(&clean(key).replace('=', "_"))
            .map(String::as_str)
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get(key)?.trim().parse().ok()
    }

    /// Stores a value and saves the file. Saving is best effort; the error is returned
    /// so the caller can mention it, but the in-memory value is kept either way.
    pub fn set(&mut self, key: &str, value: &str) -> crate::song::Result<()> {
        self.values
            .insert(clean(key).replace('=', "_"), clean(value));
        self.save()
    }

    fn save(&self) -> crate::song::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let dir = path.parent().ok_or("Invalid settings path.")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        for (key, value) in &self.values {
            writeln!(file, "{key}={value}")?;
        }
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    #[cfg(test)]
    fn at(path: PathBuf) -> Self {
        let mut settings = Self {
            path: Some(path.clone()),
            values: BTreeMap::new(),
        };
        settings.read(&path);
        settings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_and_keys_cannot_inject_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.txt");
        let mut settings = Settings::at(path.clone());
        settings.set("latency.USB=Mic\nevil", "12\nx=1").unwrap();
        settings.set("plain", "7").unwrap();
        let reopened = Settings::at(path);
        assert_eq!(reopened.get_u32("plain"), Some(7));
        assert_eq!(reopened.get("latency.USB_Micevil"), Some("12x=1"));
        assert_eq!(reopened.values.len(), 2);
    }
}

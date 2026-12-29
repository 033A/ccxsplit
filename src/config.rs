use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Config {
    pub(crate) background_apps: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            background_apps: vec![
                "firefox".into(),
                "chrome".into(),
                "brave".into(),
                "msedge".into(),
                "discord".into(),
                "obs".into(),
            ],
        }
    }
}

pub(crate) fn config_path() -> Option<PathBuf> {
    env::var("HOME")
        .ok()
        .map(|home| Path::new(&home).join(".config/ccxsplit/config.toml"))
}

pub(crate) fn load_config() -> Config {
    let Some(path) = config_path() else {
        return Config::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) fn write_default_config(force: bool) -> Result<PathBuf, String> {
    let Some(path) = config_path() else {
        return Err("Could not determine HOME directory.".to_string());
    };
    if path.exists() && !force {
        return Err(format!(
            "Config already exists at {} (use --force to overwrite).",
            path.display()
        ));
    }
    if let Some(parent) = path.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        return Err(format!("Failed to create {}: {e}", parent.display()));
    }
    let content = toml::to_string_pretty(&Config::default()).expect("Failed to serialize config");
    if let Err(e) = fs::write(&path, content) {
        return Err(format!("Failed to write {}: {e}", path.display()));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_includes_msedge_and_common_apps() {
        let cfg = Config::default();
        assert!(cfg.background_apps.contains(&"firefox".to_string()));
        assert!(cfg.background_apps.contains(&"msedge".to_string()));
        assert!(cfg.background_apps.contains(&"discord".to_string()));
    }

    #[test]
    fn toml_config_roundtrip() {
        let cfg = Config::default();
        let serialized = toml::to_string_pretty(&cfg).expect("serialize");
        let parsed: Config = toml::from_str(&serialized).expect("deserialize");
        assert_eq!(parsed, cfg);
    }
}

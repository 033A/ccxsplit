use crate::topology::PreferMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Profile {
    pub(crate) domain: Option<usize>,
    pub(crate) bg_domain: Option<usize>,
    pub(crate) all_cores: Option<bool>,
    pub(crate) proton: Option<bool>,
    pub(crate) proton_threads: Option<usize>,
    pub(crate) throttle_bg: Option<bool>,
    pub(crate) prefer: Option<PreferMode>,
    pub(crate) background_apps: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Config {
    pub(crate) background_apps: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) profiles: BTreeMap<String, Profile>,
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
            profiles: BTreeMap::new(),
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

    #[test]
    fn legacy_v020_config_without_profiles_parses() {
        let legacy = r#"
background_apps = ["firefox", "discord"]
"#;
        let parsed: Config = toml::from_str(legacy).expect("parse legacy config");
        assert_eq!(parsed.background_apps, vec!["firefox", "discord"]);
        assert!(parsed.profiles.is_empty());
    }

    #[test]
    fn config_with_profiles_parses_and_roundtrips() {
        let raw = r#"
background_apps = ["firefox", "discord"]

[profiles.cs2]
domain = 0
bg_domain = 1
proton = true
proton_threads = 16
throttle_bg = true
prefer = "cache"

[profiles.render]
all_cores = true
prefer = "freq"
background_apps = ["obs"]
"#;
        let parsed: Config = toml::from_str(raw).expect("parse config with profiles");
        assert_eq!(parsed.profiles.len(), 2);

        let cs2 = parsed.profiles.get("cs2").expect("cs2 profile");
        assert_eq!(cs2.domain, Some(0));
        assert_eq!(cs2.bg_domain, Some(1));
        assert_eq!(cs2.all_cores, None);
        assert_eq!(cs2.proton, Some(true));
        assert_eq!(cs2.proton_threads, Some(16));
        assert_eq!(cs2.throttle_bg, Some(true));
        assert_eq!(cs2.prefer, Some(PreferMode::Cache));
        assert_eq!(cs2.background_apps, None);

        let render = parsed.profiles.get("render").expect("render profile");
        assert_eq!(render.all_cores, Some(true));
        assert_eq!(render.prefer, Some(PreferMode::Freq));
        assert_eq!(render.background_apps, Some(vec!["obs".to_string()]));

        let serialized = toml::to_string_pretty(&parsed).expect("serialize");
        let reparsed: Config = toml::from_str(&serialized).expect("deserialize");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn default_config_serialization_omits_empty_profiles() {
        let serialized = toml::to_string_pretty(&Config::default()).expect("serialize");
        assert!(!serialized.contains("[profiles]"));
    }
}

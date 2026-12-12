//! Resolve local settings before opening the terminal or starting remote commands.

use std::{env, fs, io, path::PathBuf};

/// Session settings. Refresh intervals are seconds. Zero disables periodic queries while
/// preserving explicit refreshes.
#[derive(serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub host: String,
    /// Restricts displayed jobs and personal totals. Per-user QoS usage still covers the whole
    /// queue.
    pub job_prefix: String,
    pub refresh_interval: u32,
    pub log_refresh_interval: u32,
    pub history_refresh_interval: u32,
    /// Legacy configuration key that opens Resources instead of Activity at startup.
    pub show_gpu: bool,
    pub gpu_refresh_interval: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: String::new(),
            job_prefix: String::new(),
            refresh_interval: 15,
            log_refresh_interval: 5,
            history_refresh_interval: 120,
            show_gpu: false,
            gpu_refresh_interval: 120,
        }
    }
}

/// Read the optional XDG configuration file, then apply environment overrides. Reject unknown
/// keys so spelling errors cannot silently change refresh behavior.
pub fn load() -> Result<Config, String> {
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".config")));
    let mut config = Config::default();
    if let Some(dir) = dir {
        let path = dir.join("slurmlens/config.toml");
        match fs::read_to_string(&path) {
            Ok(text) => {
                config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    config.host = env::var("SLURM_HOST").unwrap_or(config.host);
    config.job_prefix = env::var("SLURM_JOB_PREFIX").unwrap_or(config.job_prefix);
    if config.host.trim().is_empty() {
        return Err("set host in slurmlens/config.toml or export SLURM_HOST".into());
    }
    Ok(config)
}

#[test]
fn prefix_is_optional_but_typos_are_rejected() {
    let config: Config = toml::from_str("host = 'lab'").unwrap();
    assert_eq!(config.host, "lab");
    assert!(config.job_prefix.is_empty());
    assert!(toml::from_str::<Config>("job_prefx = 'test-'").is_err());
}

#[test]
fn refresh_intervals_are_independent_and_nonnegative() {
    let config: Config = toml::from_str("refresh_interval = 0").unwrap();
    assert_eq!(
        (config.refresh_interval, config.log_refresh_interval),
        (0, 5)
    );
    let config: Config = toml::from_str("log_refresh_interval = 0").unwrap();
    assert_eq!(
        (config.refresh_interval, config.log_refresh_interval),
        (15, 0)
    );
    assert!(toml::from_str::<Config>("refresh_interval = -1").is_err());
}

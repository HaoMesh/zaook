use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::error::AppError;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub terminal: TerminalConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StorageConfig {
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoggingConfig {
    #[serde(default = "default_log_dir")]
    pub dir: PathBuf,
    #[serde(default = "default_log_level")]
    pub level: String,
    #[serde(default = "default_max_files")]
    pub max_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SecurityConfig {
    #[serde(default = "default_cors_origins")]
    pub cors_origins: Vec<String>,
    #[serde(default = "default_session_ttl_hours")]
    pub session_ttl_hours: u64,
    #[serde(default = "default_session_idle_minutes")]
    pub session_idle_minutes: u64,
    #[serde(default)]
    pub secure_cookie: bool,
    /// 仅这些直连反代可通过单个 X-Real-IP 声明客户端地址。
    #[serde(default)]
    pub trusted_proxies: Vec<std::net::IpAddr>,
    #[serde(default = "default_login_max_attempts")]
    pub login_max_attempts: u32,
    #[serde(default = "default_login_lockout_minutes")]
    pub login_lockout_minutes: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TerminalConfig {
    pub recordings_max_files: usize,
    pub recordings_max_age_days: u32,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            recordings_max_files: 100,
            recordings_max_age_days: 30,
        }
    }
}

fn default_host() -> String {
    if cfg!(debug_assertions) {
        "127.0.0.1".to_string()
    } else {
        "0.0.0.0".to_string()
    }
}

fn default_port() -> u16 {
    8080
}

fn default_db_path() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(".zaook-dev/zaook.db")
    } else {
        PathBuf::from("/var/lib/zaook/zaook.db")
    }
}

fn default_log_dir() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(".zaook-dev/logs")
    } else {
        PathBuf::from("/var/log/zaook")
    }
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_max_files() -> usize {
    30
}

fn default_cors_origins() -> Vec<String> {
    if cfg!(debug_assertions) {
        vec![
            "http://127.0.0.1:8790".to_string(),
            "http://localhost:8790".to_string(),
        ]
    } else {
        Vec::new()
    }
}

fn default_session_ttl_hours() -> u64 {
    168
}

fn default_session_idle_minutes() -> u64 {
    120
}

fn default_login_max_attempts() -> u32 {
    5
}

fn default_login_lockout_minutes() -> u64 {
    15
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
        }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: default_db_path(),
        }
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            dir: default_log_dir(),
            level: default_log_level(),
            max_files: default_max_files(),
        }
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            cors_origins: default_cors_origins(),
            session_ttl_hours: default_session_ttl_hours(),
            session_idle_minutes: default_session_idle_minutes(),
            secure_cookie: false,
            trusted_proxies: Vec::new(),
            login_max_attempts: default_login_max_attempts(),
            login_lockout_minutes: default_login_lockout_minutes(),
        }
    }
}

/// Default config path before any CLI / env override.
pub fn default_config_path() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(".zaook-dev/config.toml")
    } else {
        PathBuf::from("/etc/zaook/config.toml")
    }
}

/// Effective config with every path resolved against the real environment.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfig {
    pub config: Config,
    pub config_path: PathBuf,
    pub using_defaults: bool,
}

pub(crate) fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn ensure_dir(path: &Path, mode: u32) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(path)
}

pub(crate) fn private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.server.host.trim().is_empty() {
            return Err(AppError::Config("server.host must not be empty".into()));
        }
        if self.server.port == 0 {
            return Err(AppError::Config("server.port must be non-zero".into()));
        }
        if self.storage.db_path.as_os_str().is_empty() {
            return Err(AppError::Config("storage.db_path must not be empty".into()));
        }
        if self.logging.dir.as_os_str().is_empty() {
            return Err(AppError::Config("logging.dir must not be empty".into()));
        }
        let level = self.logging.level.to_ascii_lowercase();
        if !matches!(
            level.as_str(),
            "trace" | "debug" | "info" | "warn" | "error"
        ) {
            return Err(AppError::Config(format!(
                "unsupported logging.level `{}`",
                self.logging.level
            )));
        }
        if self.terminal.recordings_max_files > 100_000 {
            return Err(AppError::Config(
                "terminal.recordings_max_files must not exceed 100000".into(),
            ));
        }
        if self.terminal.recordings_max_age_days > 3650 {
            return Err(AppError::Config(
                "terminal.recordings_max_age_days must not exceed 3650".into(),
            ));
        }
        if self.security.session_ttl_hours == 0 {
            return Err(AppError::Config(
                "security.session_ttl_hours must be non-zero".into(),
            ));
        }
        if self.security.session_idle_minutes == 0 {
            return Err(AppError::Config(
                "security.session_idle_minutes must be non-zero".into(),
            ));
        }
        if self.security.login_max_attempts == 0 {
            return Err(AppError::Config(
                "security.login_max_attempts must be non-zero".into(),
            ));
        }
        if self.security.login_lockout_minutes == 0 {
            return Err(AppError::Config(
                "security.login_lockout_minutes must be non-zero".into(),
            ));
        }
        Ok(())
    }

    /// Load `config_path` when it exists, otherwise write a default file to it.
    /// `data_dir` (CLI `--data-dir` / `ZAOOK_DATA_DIR`) relocates the config,
    /// database and log directory under one directory.
    pub fn load_or_init(
        explicit_config: Option<&Path>,
        data_dir: Option<&Path>,
    ) -> Result<ResolvedConfig, AppError> {
        Self::resolve(explicit_config, data_dir, true)
    }

    /// Maintenance commands use the same paths, without writing a missing config.
    pub fn load_readonly(
        explicit_config: Option<&Path>,
        data_dir: Option<&Path>,
    ) -> Result<ResolvedConfig, AppError> {
        Self::resolve(explicit_config, data_dir, false)
    }

    fn resolve(
        explicit_config: Option<&Path>,
        data_dir: Option<&Path>,
        initialize: bool,
    ) -> Result<ResolvedConfig, AppError> {
        let config_path = match (explicit_config, data_dir) {
            (Some(path), _) => path.to_path_buf(),
            (None, Some(dir)) => dir.join("config.toml"),
            (None, None) => default_config_path(),
        };
        let base = parent_dir(&config_path);
        let (mut config, using_defaults) = match fs::read_to_string(&config_path) {
            Ok(text) => {
                // TOML diagnostics can include the entire line, including secrets.
                let config = toml::from_str::<Config>(&text).map_err(|_| {
                    AppError::Config(format!("配置文件格式错误：{}", config_path.display()))
                })?;
                (config, false)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut config = Config::default();
                // Persist relative defaults beside a custom/development config. The
                // release default must use FHS paths even on the very first boot.
                if cfg!(debug_assertions) || config_path != default_config_path() {
                    config.storage.db_path = "zaook.db".into();
                    config.logging.dir = "logs".into();
                }
                (config, true)
            }
            Err(e) => {
                return Err(AppError::Config(format!(
                    "无法读取配置文件 {}：{e}",
                    config_path.display()
                )));
            }
        };

        if let Some(dir) = data_dir {
            config.storage.db_path = dir.join("zaook.db");
            config.logging.dir = dir.join("logs");
        }
        config.validate()?;
        if initialize && using_defaults {
            ensure_dir(base, 0o750)?;
            let text = toml::to_string_pretty(&config)?;
            private_file(&config_path)?.write_all(text.as_bytes())?;
        }
        if data_dir.is_none() {
            if config.storage.db_path.is_relative() {
                config.storage.db_path = base.join(&config.storage.db_path);
            }
            if config.logging.dir.is_relative() {
                config.logging.dir = base.join(&config.logging.dir);
            }
        }

        Ok(ResolvedConfig {
            config,
            config_path,
            using_defaults,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zaook-config-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_config_is_valid_and_roundtrips() {
        let cfg = Config::default();
        cfg.validate().unwrap();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn load_or_init_creates_file_and_dirs_under_data_dir() {
        let dir = temp_dir("data-dir");
        let resolved = Config::load_or_init(None, Some(&dir)).unwrap();
        assert!(resolved.using_defaults);
        assert_eq!(resolved.config_path, dir.join("config.toml"));
        assert_eq!(resolved.config.storage.db_path, dir.join("zaook.db"));
        assert_eq!(resolved.config.logging.dir, dir.join("logs"));
        assert!(dir.join("config.toml").exists());

        // Second load reads the existing file instead of overwriting it.
        let again = Config::load_or_init(None, Some(&dir)).unwrap();
        assert!(!again.using_defaults);
        assert_eq!(again.config, resolved.config);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logging_retention_and_packaged_defaults() {
        let old: Config = toml::from_str("[logging]\nlevel = 'debug'").unwrap();
        assert_eq!(old.logging.max_files, 30);
        for limit in [0, 7] {
            let cfg: Config = toml::from_str(&format!("[logging]\nmax_files = {limit}")).unwrap();
            assert_eq!(cfg.logging.max_files, limit);
            cfg.validate().unwrap();
        }
        let cfg: Config =
            toml::from_str(include_str!("../../../packaging/config.example.toml")).unwrap();
        cfg.validate().unwrap();
        let mut release = Config::default();
        release.server.host = "0.0.0.0".into();
        release.storage.db_path = "/var/lib/zaook/zaook.db".into();
        release.logging.dir = "/var/log/zaook".into();
        release.security.cors_origins.clear();
        assert_eq!(cfg, release);
    }

    #[test]
    fn terminal_retention_defaults_and_limits() {
        let old: Config = toml::from_str("[server]\nport = 9090").unwrap();
        assert_eq!(old.terminal.recordings_max_files, 100);
        assert_eq!(old.terminal.recordings_max_age_days, 30);
        let mut cfg: Config = toml::from_str("[terminal]\nrecordings_max_files = 0").unwrap();
        assert_eq!(cfg.terminal.recordings_max_files, 0);
        assert_eq!(cfg.terminal.recordings_max_age_days, 30);
        cfg.terminal.recordings_max_age_days = 0;
        cfg.validate().unwrap();
        cfg.terminal.recordings_max_files = 100_001;
        assert!(cfg.validate().is_err());
        cfg.terminal.recordings_max_files = 100_000;
        cfg.terminal.recordings_max_age_days = 3651;
        assert!(cfg.validate().is_err());
        cfg.terminal.recordings_max_age_days = 3650;
        cfg.validate().unwrap();
    }

    #[test]
    fn missing_config_resolves_consistently_without_maintenance_writes() {
        let dir = temp_dir("fresh");
        let path = dir.join("etc/config.toml");
        let read = Config::load_readonly(Some(&path), None).unwrap();
        assert!(read.using_defaults);
        assert!(!path.exists());
        let fresh = Config::load_or_init(Some(&path), None).unwrap();
        assert_eq!(read.config, fresh.config);
        assert_eq!(
            fresh.config,
            Config::load_or_init(Some(&path), None).unwrap().config
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn relative_paths_resolve_against_config_dir() {
        let dir = temp_dir("relative");
        let cfg_path = dir.join("config.toml");
        let raw = r#"
[server]
host = "127.0.0.1"
port = 9090

[storage]
db_path = "data/zaook.db"

[logging]
dir = "logs"
level = "debug"
"#;
        fs::write(&cfg_path, raw).unwrap();
        let resolved = Config::load_or_init(Some(&cfg_path), None).unwrap();
        assert_eq!(resolved.config.storage.db_path, dir.join("data/zaook.db"));
        assert_eq!(resolved.config.logging.dir, dir.join("logs"));
        assert_eq!(resolved.config.server.port, 9090);

        let bad = r#"
[server]
port = 0
"#;
        fs::write(&cfg_path, bad).unwrap();
        assert!(Config::load_or_init(Some(&cfg_path), None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}

//! 配置加载/解析错误类型（`ConfigError`）。

use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("command line requested config file {path}, but it does not exist")]
    NotFound { path: PathBuf },

    #[error("failed to read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse TOML in {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("failed to deserialize merged configuration [{files}]: {message}")]
    MergedParse { files: String, message: String },

    #[error("invalid configuration: {0}")]
    Invalid(String),
}

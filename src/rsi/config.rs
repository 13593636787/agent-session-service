use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

pub const DEFAULT_SHADOW_SAMPLE_RATE: f64 = 0.2;
pub const DEFAULT_SIGNALS_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const MIN_SIGNALS_MAX_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_SIGNALS_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RsiConfig {
    pub enabled: bool,
    pub state_dir: PathBuf,
    pub active_profile_path: Option<PathBuf>,
    pub shadow_profile_path: Option<PathBuf>,
    pub shadow_sample_rate: f64,
    pub signals_max_file_bytes: u64,
    pub allow_admin_hot_swap: bool,
}

impl Default for RsiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            state_dir: PathBuf::from("./rsi_state"),
            active_profile_path: None,
            shadow_profile_path: None,
            shadow_sample_rate: DEFAULT_SHADOW_SAMPLE_RATE,
            signals_max_file_bytes: DEFAULT_SIGNALS_MAX_FILE_BYTES,
            allow_admin_hot_swap: true,
        }
    }
}

fn has_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

impl RsiConfig {
    pub fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if !self.shadow_sample_rate.is_finite()
            || !(0.0..=1.0).contains(&self.shadow_sample_rate)
            || !(MIN_SIGNALS_MAX_FILE_BYTES..=MAX_SIGNALS_MAX_FILE_BYTES)
                .contains(&self.signals_max_file_bytes)
        {
            return Err(Error::Invalid("invalid_rsi_config"));
        }
        let dir = self.state_dir.to_string_lossy();
        if dir.trim().is_empty()
            || dir.len() > 512
            || dir.chars().any(char::is_control)
            || has_parent_dir(&self.state_dir)
        {
            return Err(Error::Invalid("invalid_rsi_state_dir"));
        }
        for path in [
            self.active_profile_path.as_ref(),
            self.shadow_profile_path.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let s = path.to_string_lossy();
            if s.trim().is_empty()
                || s.len() > 512
                || s.chars().any(char::is_control)
                || has_parent_dir(path)
            {
                return Err(Error::Invalid("invalid_rsi_profile_path"));
            }
        }
        Ok(())
    }
}

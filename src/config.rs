use crate::{
    error::{Error, Result},
    lifecycle::MaintenanceConfig,
    model::ModelConfig,
    recall::RecallConfig,
};
use serde::Deserialize;
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSocket {
    pub agent_id: String,
    pub socket_path: PathBuf,
    pub allowed_uids: Vec<u32>,
    #[serde(default)]
    pub admin: bool,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub database_path: PathBuf,
    pub agents: Vec<AgentSocket>,
    pub model: ModelConfig,
    #[serde(default)]
    pub recall: RecallConfig,
    #[serde(default)]
    pub maintenance: MaintenanceConfig,
    pub memory_policy_path: Option<PathBuf>,
    #[serde(default)]
    pub development_mode: bool,
    #[serde(default = "connections")]
    pub max_connections: usize,
    #[serde(default = "request_timeout")]
    pub request_timeout_ms: u64,
}
fn connections() -> usize {
    64
}
fn request_timeout() -> u64 {
    5000
}
impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text).map_err(|_| Error::Invalid("config_invalid"))?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<()> {
        crate::private_policy::rules()?;
        crate::memory_stages::policy()?;
        let mut paths = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut peer_uids = BTreeSet::new();
        if self.agents.is_empty()
            || self.agents.len() > 32
            || !(1..=1024).contains(&self.max_connections)
            || !(100..=30000).contains(&self.request_timeout_ms)
            || !(1000..=180000).contains(&self.maintenance.deadline_ms)
            || !(100..=10000).contains(&self.maintenance.poll_ms)
            || !(1..=4).contains(&self.maintenance.workers)
            || self.database_path.as_os_str().is_empty()
        {
            return Err(Error::Invalid("config_limits"));
        }
        for agent in &self.agents {
            if !self.development_mode
                && agent.allowed_uids.iter().any(|uid| !peer_uids.insert(*uid))
            {
                return Err(Error::Invalid("agent_uid_overlap"));
            }
            if agent.agent_id == "master_agent"
                || agent.agent_id.is_empty()
                || agent.agent_id.len() > 64
                || !agent
                    .agent_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !agent.socket_path.is_absolute()
                || agent.socket_path.as_os_str().len() > 100
                || agent.allowed_uids.is_empty()
                || agent.allowed_uids.len() > 32
                || !paths.insert(agent.socket_path.clone())
                || !ids.insert(agent.agent_id.clone())
            {
                return Err(Error::Invalid("agent_socket_config"));
            }
        }
        Ok(())
    }
}

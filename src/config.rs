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
    /// Exactly one non-admin agent owns the public dialogue, summaries and shared memory.
    #[serde(default)]
    pub public_writer: bool,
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
        let mut public_writers = 0;
        let mut peer_uids = BTreeSet::new();
        if self.agents.is_empty()
            || self.agents.len() > 32
            || !(1..=1024).contains(&self.max_connections)
            || !(100..=180000).contains(&self.request_timeout_ms)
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
            if agent.public_writer {
                public_writers += 1;
                if agent.admin {
                    return Err(Error::Invalid("admin_agent_cannot_be_public_writer"));
                }
            }
        }
        if public_writers != 1 {
            return Err(Error::Invalid("public_writer_required"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_has_one_explicit_public_writer_and_private_agents() {
        let config = Config::parse(include_str!("../config/service.example.toml")).unwrap();
        let public = config
            .agents
            .iter()
            .filter(|agent| agent.public_writer)
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(public, vec!["master-agent"]);
        assert!(config
            .agents
            .iter()
            .any(|agent| agent.agent_id == "ha_agent" && !agent.public_writer));
        assert!(config
            .agents
            .iter()
            .any(|agent| agent.agent_id == "uclaw" && !agent.public_writer));
    }

    #[test]
    fn public_writer_is_required_and_unique() {
        let source = include_str!("../config/service.example.toml");
        assert!(
            Config::parse(&source.replace("public_writer = true", "public_writer = false"))
                .is_err()
        );
        assert!(
            Config::parse(&source.replace("public_writer = false", "public_writer = true"))
                .is_err()
        );
    }

    #[test]
    fn adding_private_agent_is_config_only() {
        let source = format!(
            "{}\n[[agents]]\nagent_id = \"future-agent\"\nsocket_path = \"/run/agent-session/future-agent.sock\"\nallowed_uids = [1003]\npublic_writer = false\n",
            include_str!("../config/service.example.toml")
        );
        let config = Config::parse(&source).unwrap();
        assert!(config.agents.iter().any(|agent| {
            agent.agent_id == "future-agent"
                && !agent.public_writer
                && agent.allowed_uids == vec![1003]
        }));
    }
}

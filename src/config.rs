use crate::{
    error::{Error, Result},
    langfuse::LangfuseConfig,
    lifecycle::MaintenanceConfig,
    model::ModelConfig,
    recall::RecallConfig,
    rsi::RsiConfig,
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
    #[serde(default)]
    pub langfuse: LangfuseConfig,
    #[serde(default)]
    pub rsi: RsiConfig,
    pub memory_policy_path: Option<PathBuf>,
    #[serde(default)]
    pub development_mode: bool,
    #[serde(default = "connections")]
    pub max_connections: usize,
    #[serde(default = "request_timeout")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_lang")]
    pub default_lang: String,
}
fn connections() -> usize {
    64
}
fn request_timeout() -> u64 {
    10000
}
fn default_lang() -> String {
    "zh-Hans".into()
}
impl Config {
    pub fn parse_unvalidated(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|_| Error::Invalid("config_invalid"))
    }
    pub fn parse(text: &str) -> Result<Self> {
        let config = Self::parse_unvalidated(text)?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<()> {
        crate::private_policy::rules()?;
        crate::memory_stages::policy()?;
        self.model.validate(self.maintenance.workers)?;
        self.recall.validate()?;
        self.langfuse.validate()?;
        self.rsi.validate()?;
        if crate::lang::Lang::parse_strict(&self.default_lang).is_none() {
            return Err(Error::Invalid("invalid_default_lang"));
        }
        let min_request_timeout = self
            .recall
            .timeout_ms
            .max(self.recall.private_memory_timeout_ms)
            .saturating_add(1000);
        if self.request_timeout_ms < min_request_timeout {
            return Err(Error::Invalid("request_timeout_below_recall_budget"));
        }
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
            || !(1024..=65536).contains(&self.maintenance.summary_max_bytes)
            || self.database_path.as_os_str().is_empty()
        {
            return Err(Error::Invalid("config_limits"));
        }
        let db_str = self
            .database_path
            .to_str()
            .ok_or(Error::Invalid("invalid_database_path"))?;
        if db_str.contains("${storage_path}")
            || db_str.chars().any(char::is_control)
            || self
                .database_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Error::Invalid("invalid_database_path"));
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
                || agent
                    .socket_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                || agent
                    .socket_path
                    .to_str()
                    .is_none_or(|s| s.chars().any(char::is_control))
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


#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliOverrides {
    pub config_path: PathBuf,
    pub console_config_path: Option<PathBuf>,
    pub db_path: Option<PathBuf>,
    pub public_writer: Option<String>,
    pub agent_sockets: Vec<(String, PathBuf)>,
    pub peer_uids: Vec<(String, u32)>,
}

impl CliOverrides {
    pub fn parse_args<I, S>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
        let mut out = Self::default();
        let mut i = 1;
        while i < items.len() {
            let flag = items[i].as_str();
            let next = |idx: usize| -> Result<&str> {
                items
                    .get(idx + 1)
                    .map(String::as_str)
                    .ok_or(Error::Invalid("usage_ug_agent_sessiond_--config_path"))
            };
            match flag {
                "--config" => {
                    out.config_path = PathBuf::from(next(i)?);
                    i += 2;
                }
                "--console-config" => {
                    out.console_config_path = Some(PathBuf::from(next(i)?));
                    i += 2;
                }
                "--db-path" => {
                    out.db_path = Some(PathBuf::from(next(i)?));
                    i += 2;
                }
                "--public-writer" => {
                    out.public_writer = Some(next(i)?.to_owned());
                    i += 2;
                }
                "--agent-socket" => {
                    let raw = next(i)?;
                    let (id, path) = raw
                        .split_once('=')
                        .ok_or(Error::Invalid("invalid_agent_socket_override"))?;
                    if id.is_empty() || path.is_empty() {
                        return Err(Error::Invalid("invalid_agent_socket_override"));
                    }
                    out.agent_sockets.push((id.to_owned(), PathBuf::from(path)));
                    i += 2;
                }
                "--ha-peer-uid" => {
                    let uid: u32 = next(i)?
                        .parse()
                        .map_err(|_| Error::Invalid("invalid_peer_uid"))?;
                    out.peer_uids.push(("ha".to_owned(), uid));
                    i += 2;
                }
                "--uclaw-peer-uid" => {
                    let uid: u32 = next(i)?
                        .parse()
                        .map_err(|_| Error::Invalid("invalid_peer_uid"))?;
                    out.peer_uids.push(("uclaw".to_owned(), uid));
                    i += 2;
                }
                "--admin-peer-uid" => {
                    let uid: u32 = next(i)?
                        .parse()
                        .map_err(|_| Error::Invalid("invalid_peer_uid"))?;
                    out.peer_uids.push(("admin".to_owned(), uid));
                    i += 2;
                }
                _ => return Err(Error::Invalid("usage_ug_agent_sessiond_--config_path")),
            }
        }
        if out.config_path.as_os_str().is_empty() {
            return Err(Error::Invalid("usage_ug_agent_sessiond_--config_path"));
        }
        Ok(out)
    }
}

pub fn read_bounded_regular_file(
    path: &std::path::Path,
    max_bytes: usize,
    unreadable_err: &'static str,
    too_large_err: &'static str,
) -> Result<String> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;
    let lmeta = std::fs::symlink_metadata(path).map_err(|_| Error::Invalid(unreadable_err))?;
    if !lmeta.is_file() || lmeta.file_type().is_symlink() {
        return Err(Error::Invalid(unreadable_err));
    }
    if lmeta.len() > max_bytes as u64 {
        return Err(Error::Invalid(too_large_err));
    }
    let file = std::fs::File::open(path).map_err(|_| Error::Invalid(unreadable_err))?;
    let meta = file.metadata().map_err(|_| Error::Invalid(unreadable_err))?;
    if !meta.is_file() || meta.dev() != lmeta.dev() || meta.ino() != lmeta.ino() {
        return Err(Error::Invalid(unreadable_err));
    }
    if meta.len() > max_bytes as u64 {
        return Err(Error::Invalid(too_large_err));
    }
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| Error::Invalid(unreadable_err))?;
    if buf.len() > max_bytes {
        return Err(Error::Invalid(too_large_err));
    }
    String::from_utf8(buf).map_err(|_| Error::Invalid(unreadable_err))
}

pub fn read_console_storage_path(console_config_path: &std::path::Path) -> Result<PathBuf> {
    let text = read_bounded_regular_file(
        console_config_path,
        65536,
        "console_config_unreadable",
        "console_config_too_large",
    )?;
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| Error::Invalid("console_config_invalid_json"))?;
    let raw = val
        .get("storage_path")
        .and_then(serde_json::Value::as_str)
        .ok_or(Error::Invalid("console_config_missing_storage_path"))?;
    if raw.is_empty()
        || raw == "/"
        || raw.len() > 512
        || raw.trim() != raw
        || raw.chars().any(char::is_control)
    {
        return Err(Error::Invalid("console_config_invalid_storage_path"));
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::Invalid("console_config_invalid_storage_path"));
    }
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(Error::Invalid("console_config_invalid_storage_path"));
            }
        }
    }
    if let Ok(sp_meta) = std::fs::symlink_metadata(&path) {
        if !sp_meta.is_dir() {
            return Err(Error::Invalid("console_config_invalid_storage_path"));
        }
    }
    Ok(path)
}

pub fn expand_database_path(
    raw: &std::path::Path,
    storage_path: Option<&std::path::Path>,
) -> Result<PathBuf> {
    let raw_str = raw
        .to_str()
        .ok_or(Error::Invalid("invalid_database_path"))?;
    let expanded = if raw_str.contains("${storage_path}") {
        let Some(sp) = storage_path else {
            return Err(Error::Invalid("missing_storage_path"));
        };
        let sp_str = sp
            .to_str()
            .ok_or(Error::Invalid("console_config_invalid_storage_path"))?;
        let trimmed = sp_str.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(Error::Invalid("console_config_invalid_storage_path"));
        }
        PathBuf::from(raw_str.replace("${storage_path}", trimmed))
    } else {
        raw.to_path_buf()
    };
    let exp_str = expanded
        .to_str()
        .ok_or(Error::Invalid("invalid_database_path"))?;
    if expanded.as_os_str().is_empty()
        || !expanded.is_absolute()
        || exp_str.contains("${storage_path}")
        || exp_str.chars().any(char::is_control)
        || expanded
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::Invalid("invalid_database_path"));
    }
    Ok(expanded)
}

impl Config {
    pub fn apply_overrides(&mut self, overrides: &CliOverrides) -> Result<()> {
        let storage_path = match overrides.console_config_path.as_deref() {
            Some(path) => Some(read_console_storage_path(path)?),
            None => None,
        };
        if let Some(ref db_override) = overrides.db_path {
            self.database_path = expand_database_path(db_override, storage_path.as_deref())?;
        } else if self
            .database_path
            .to_str()
            .is_some_and(|s| s.contains("${storage_path}"))
        {
            self.database_path =
                expand_database_path(&self.database_path, storage_path.as_deref())?;
        } else if let Some(ref sp) = storage_path {
            self.database_path = sp.join("agent-session").join("session.sqlite");
        }
        if let Some(ref writer_id) = overrides.public_writer {
            for agent in &mut self.agents {
                agent.public_writer = agent.agent_id == *writer_id;
            }
        }
        for (agent_id, socket_path) in &overrides.agent_sockets {
            if let Some(existing) = self.agents.iter_mut().find(|a| a.agent_id == *agent_id) {
                existing.socket_path = socket_path.clone();
            } else {
                return Err(Error::Invalid("unknown_agent_socket_override"));
            }
        }
        if !overrides.peer_uids.is_empty() {
            let mut ha_uids = BTreeSet::new();
            let mut uclaw_uids = BTreeSet::new();
            let mut admin_uids = BTreeSet::new();
            for (kind, uid) in &overrides.peer_uids {
                match kind.as_str() {
                    "ha" => {
                        ha_uids.insert(*uid);
                    }
                    "uclaw" => {
                        uclaw_uids.insert(*uid);
                    }
                    "admin" => {
                        admin_uids.insert(*uid);
                    }
                    _ => {}
                }
            }
            let mut matched_ha = false;
            let mut matched_uclaw = false;
            let mut matched_admin = false;
            for agent in &mut self.agents {
                if !ha_uids.is_empty() && matches!(agent.agent_id.as_str(), "ha" | "ha_agent") {
                    agent.allowed_uids = ha_uids.iter().copied().collect();
                    matched_ha = true;
                } else if !uclaw_uids.is_empty() && agent.agent_id == "uclaw" {
                    agent.allowed_uids = uclaw_uids.iter().copied().collect();
                    matched_uclaw = true;
                } else if !admin_uids.is_empty() && agent.admin {
                    agent.allowed_uids = admin_uids.iter().copied().collect();
                    matched_admin = true;
                }
            }
            if (!ha_uids.is_empty() && !matched_ha)
                || (!uclaw_uids.is_empty() && !matched_uclaw)
                || (!admin_uids.is_empty() && !matched_admin)
            {
                return Err(Error::Invalid("unknown_peer_uid_override"));
            }
        }
        self.validate()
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

    #[test]
    fn private_memory_timeout_defaults_to_4s_and_is_configurable() {
        let example = include_str!("../config/service.example.toml");
        let parsed = Config::parse(example).unwrap();
        assert_eq!(parsed.recall.private_memory_timeout_ms, 4000);
        assert_eq!(parsed.recall.timeout_ms, 3000);

        let omitted = example.replace("private_memory_timeout_ms = 4000\n", "");
        let parsed_default = Config::parse(&omitted).unwrap();
        assert_eq!(parsed_default.recall.private_memory_timeout_ms, 4000);

        let custom = example.replace(
            "private_memory_timeout_ms = 4000",
            "private_memory_timeout_ms = 6500",
        );
        let parsed_custom = Config::parse(&custom).unwrap();
        assert_eq!(parsed_custom.recall.private_memory_timeout_ms, 6500);

        let too_small = example.replace(
            "private_memory_timeout_ms = 4000",
            "private_memory_timeout_ms = 10",
        );
        assert!(Config::parse(&too_small).is_err());

        let too_large = example.replace(
            "private_memory_timeout_ms = 4000",
            "private_memory_timeout_ms = 200000",
        );
        assert!(Config::parse(&too_large).is_err());
    }
}

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CURRENT_RSI_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TextOverlayHarness {
    pub extra_zh_recall_fillers: Vec<String>,
    pub extra_latin_recall_fillers: Vec<String>,
    pub extra_latin_recall_filler_words: Vec<String>,
    pub extra_zh_phrase_stops: Vec<String>,
    pub extra_latin_stops: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PrefilterOverlayHarness {
    pub extra_private_noise_phrases: Vec<String>,
    pub extra_private_no_info_phrases: Vec<String>,
    pub extra_private_no_recall_phrases: Vec<String>,
    pub extra_private_durable_phrases: Vec<String>,
    pub extra_public_eligible_phrases: BTreeMap<String, Vec<String>>,
    pub extra_public_temporary_phrases: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessProfile {
    pub schema_version: u32,
    pub version: String,
    pub parent_version: Option<String>,
    pub text_overlay: TextOverlayHarness,
    pub prefilter_overlay: PrefilterOverlayHarness,
}

impl Default for HarnessProfile {
    fn default() -> Self {
        Self::baseline()
    }
}

impl HarnessProfile {
    pub fn baseline() -> Self {
        Self {
            schema_version: CURRENT_RSI_SCHEMA_VERSION,
            version: "E0".to_owned(),
            parent_version: None,
            text_overlay: TextOverlayHarness::default(),
            prefilter_overlay: PrefilterOverlayHarness::default(),
        }
    }

    pub fn parse_toml(text: &str) -> Result<Self> {
        let mut profile: Self =
            toml::from_str(text).map_err(|_| Error::Invalid("invalid_rsi_profile"))?;
        profile.normalize_and_validate()?;
        Ok(profile)
    }

    pub fn parse_json(text: &str) -> Result<Self> {
        let mut profile: Self =
            serde_json::from_str(text).map_err(|_| Error::Invalid("invalid_rsi_profile"))?;
        profile.normalize_and_validate()?;
        Ok(profile)
    }

    pub fn normalize_and_validate(&mut self) -> Result<()> {
        crate::rsi::bounds::normalize_and_validate_profile(self)
    }
}

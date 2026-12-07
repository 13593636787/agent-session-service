//! Bounded syntax recovery. No model text becomes trusted evidence here.
use serde_json::Value;

#[derive(Debug)]
pub(super) struct Failure {
    pub original_error: String,
}
pub(super) struct Recovered {
    pub value: Value,
    pub stage: &'static str,
}

pub(super) fn recover(task: &str, raw: &str) -> Result<Recovered, Failure> {
    let original_error = match strict_json(raw.as_bytes()) {
        Ok(value) if value.is_object() => {
            return Ok(Recovered {
                value,
                stage: "parsed",
            })
        }
        Ok(_) => "expected a JSON object".to_owned(),
        Err(e) => e.to_string(),
    };
    let failure = || Failure {
        original_error: original_error.clone(),
    };
    // Duplicate keys have ambiguous meaning. Neither repair nor extraction may
    // choose a value; the model must return a new unambiguous object instead.
    if original_error.contains("duplicate_key") {
        return Err(failure());
    }
    let text = raw.trim();
    let text = text
        .strip_prefix("```")
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .map(|s| s.strip_prefix("json").unwrap_or(s).trim())
        .unwrap_or(text);
    if let Some(value) = standard_repair(text) {
        return Ok(Recovered {
            value,
            stage: "syntax_repaired",
        });
    }
    if let Some(value) = fields(task, text) {
        return Ok(Recovered {
            value,
            stage: "fields_recovered",
        });
    }
    Err(failure())
}

fn standard_repair(raw: &str) -> Option<Value> {
    // jsonrepair-rs performs syntax recovery only.  Its output is still
    // untrusted model text, so parse it with the duplicate-key rejecting
    // decoder before returning it to schema validation.
    let repaired = json_repair::jsonrepair(raw).ok()?;
    strict_json(repaired.as_bytes())
        .ok()
        .filter(Value::is_object)
}

fn required(task: &str) -> Option<&'static [&'static str]> {
    Some(match task {
        "extract_public_memory" => &["shared"],
        "extract_private_memory" => &["private"],
        "search_plan" => &["date_term", "keywords"],
        "select_memory" => &["ids"],
        "note_refine" => &["has_value", "refined_dialogue"],
        "dream_consolidate" => &["triggers", "merges", "deletes"],
        _ => return None,
    })
}

fn fields(task: &str, raw: &str) -> Option<Value> {
    let required = required(task)?;
    let mut rest = raw.trim();
    // Only one outer record. Do not fish through prose, nested objects, or
    // multiple competing JSON answers to find a convenient value.
    rest = rest.strip_prefix('{').unwrap_or(rest);
    let mut values = serde_json::Map::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut count = 0;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ';');
        if rest.is_empty() || rest == "}" {
            break;
        }
        count += 1;
        if count > 32 {
            return None;
        }
        let key;
        if rest.starts_with('"') {
            let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            key = stream.next()?.ok()?;
            rest = &rest[stream.byte_offset()..];
        } else if let Some(tail) = rest.strip_prefix('\'') {
            let end = tail.find('\'')?;
            key = tail[..end].to_owned();
            rest = &tail[end + 1..];
        } else {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
            key = rest[..end].to_owned();
            rest = &rest[end..];
        }
        if key.is_empty() || !seen.insert(key.clone()) {
            return None;
        }
        rest = rest.trim_start().strip_prefix(':')?.trim_start();
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Unique>();
        let value = stream.next()?.ok()?.0;
        rest = &rest[stream.byte_offset()..];
        if required.contains(&key.as_str()) {
            let valid = match key.as_str() {
                "has_value" => value.is_boolean(),
                "refined_dialogue" => value.is_string(),
                _ => value.is_array(),
            };
            if !valid {
                return None;
            }
            values.insert(key, value);
        } else {
            // Do not erase unknown fields to manufacture a schema-valid object.
            // Ask the model for an unambiguous record instead.
            return None;
        }
    }
    required
        .iter()
        .all(|k| values.contains_key(*k))
        .then_some(Value::Object(values))
}

use serde::{
    de::{MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::Map;
use std::fmt;
// serde_json::Value normally accepts duplicate object keys. Model-controlled
// writes must never silently change meaning when a key appears twice.
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Strict;
        impl<'de> Visitor<'de> for Strict {
            type Value = Unique;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON with unique keys")
            }
            fn visit_bool<E: serde::de::Error>(
                self,
                value: bool,
            ) -> std::result::Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> std::result::Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> std::result::Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> std::result::Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> std::result::Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_string<E: serde::de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut values = Vec::new();
                while let Some(Unique(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(Unique(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut values = Map::new();
                while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
                    if values.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate_key"));
                    }
                }
                Ok(Unique(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(Strict)
    }
}
pub(super) fn strict_json(bytes: &[u8]) -> std::result::Result<Value, serde_json::Error> {
    serde_json::from_slice::<Unique>(bytes).map(|value| value.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn syntax_recovery_preserves_strings_and_complete_values() {
        for raw in [
            r#"{"ids":["c0",],}"#,
            r#"{"ids":["c0"]"#,
            "```json\n{\"ids\":[\"c0\"]}\n```",
        ] {
            let got = recover("select_memory", raw).unwrap();
            assert_eq!(got.value, json!({"ids":["c0"]}));
            assert_eq!(got.stage, "syntax_repaired");
        }
        let raw = r#"{"private":[{"text":"逗号,}与转义\"保留"}],}"#;
        assert_eq!(
            recover("extract_private_memory", raw).unwrap().value["private"][0]["text"],
            "逗号,}与转义\"保留"
        );
    }
    #[test]
    fn json_fences_allow_optional_whitespace_but_not_multiple_answers() {
        for raw in [
            "```json{\"ids\":[]}\n```",
            "```json\r\n{\"ids\":[]}\r\n```",
            "``` {\"ids\":[]} ```",
        ] {
            assert_eq!(
                recover("select_memory", raw).unwrap().value,
                json!({"ids":[]})
            );
        }
        for raw in [
            "```json{\"ids\":[]} ``` explanation",
            "```json{\"ids\":[]} ``` ```json{\"ids\":[\"c0\"]}```",
        ] {
            assert!(recover("select_memory", raw).is_err());
        }
    }
    #[test]
    fn extracts_only_complete_unique_required_root_fields() {
        for raw in [
            r#"{date_term:[];keywords:["营地"]}"#,
            r#"{"date_term":[] "keywords":["营地"]}"#,
            r#"'date_term':[], 'keywords':["营地"]"#,
        ] {
            let got = recover("search_plan", raw).unwrap();
            assert_eq!(got.value, json!({"date_term":[],"keywords":["营地"]}));
            assert!(matches!(got.stage, "syntax_repaired" | "fields_recovered"));
        }
        for raw in [
            r#"{"date_term":[],"keywords":[],"keywords":["x"]}"#,
            r#"{"nested":{"ids":[]}} trailing"#,
            r#"{"ids":[]} {"ids":["c0"]}"#,
            r#"{ids:[],ids:["c0"]}"#,
        ] {
            assert!(
                recover(
                    if raw.contains("ids") {
                        "select_memory"
                    } else {
                        "search_plan"
                    },
                    raw
                )
                .is_err(),
                "{raw}"
            );
        }
    }
    #[test]
    fn standard_repair_recovers_extra_array_closer_from_explicit_validity() {
        let raw = r#"{"private":[{"operation":"upsert","target_ids":[],"text":"用户这周准备去泰山旅游，下个月3号有一个会议。","recall_triggers":["本周","下周","旅行","爬山","会议"],"validity_date":"","evidence":"我这周准备去泰山旅游，下个月3号还有一个会议"}]}]"#;
        let recovered = recover("extract_private_memory", raw).unwrap();
        assert_eq!(recovered.stage, "syntax_repaired");
        assert_eq!(
            recovered.value["private"][0]["text"],
            "用户这周准备去泰山旅游，下个月3号有一个会议。"
        );
    }

    #[test]
    fn preserves_first_error_instead_of_repair_error() {
        let raw = r#"{"ids":[]} {"ids":["c0"]}"#;
        assert_eq!(
            recover("select_memory", raw).err().unwrap().original_error,
            strict_json(raw.as_bytes()).unwrap_err().to_string()
        );
    }

    #[test]
    fn field_recovery_must_not_hide_unknown_fields_from_schema_validation() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SelectMemory {
            ids: Vec<String>,
        }

        let recovered = recover("select_memory", r#"{ids:[], permission:"approved"}"#).unwrap();
        // Syntax recovery must preserve the extra field so the owning schema
        // rejects it instead of silently manufacturing a valid proposal.
        assert_eq!(recovered.value["permission"], "approved");
        assert!(serde_json::from_value::<SelectMemory>(recovered.value).is_err());
        let valid: SelectMemory = serde_json::from_value(json!({"ids":[]})).unwrap();
        assert!(valid.ids.is_empty());

        let recovered =
            recover("dream_consolidate", r#"{triggers:[];merges:[];deletes:[]}"#).unwrap();
        assert_eq!(
            recovered.value,
            json!({"triggers":[],"merges":[],"deletes":[]})
        );
    }
}

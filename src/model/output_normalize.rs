//! Tolerant, deterministic normalization of model-owned proposal shapes.
//!
//! This layer may fill omitted presentation fields and recover unambiguous
//! container placement. It never supplies evidence, invents memory content,
//! or bypasses the admission checks owned by extraction and Dream.
use serde_json::{json, Map, Value};

pub(super) fn task_output(task: &str, value: Value) -> Value {
    match task {
        "extract_public_memory" => public(value),
        "extract_private_memory" => private(value),
        "dream_consolidate" => dream(value),
        "search_plan" => {
            let object = value.as_object();
            json!({
                "date_term": array_of_strings(object.and_then(|o| o.get("date_term"))),
                "keywords": array_of_strings(object.and_then(|o| o.get("keywords"))),
            })
        }
        "select_memory" => {
            let ids = value
                .as_object()
                .and_then(|o| o.get("ids"))
                .map(|v| array_of_strings(Some(v)))
                .unwrap_or_default();
            json!({"ids": ids})
        }
        "note_refine" => {
            let object = value.as_object();
            json!({
                "has_value": object
                    .and_then(|o| o.get("has_value"))
                    .is_some_and(loose_bool),
                "refined_dialogue": object
                    .and_then(|o| o.get("refined_dialogue"))
                    .and_then(loose_string)
                    .unwrap_or_default(),
            })
        }
        _ => value,
    }
}

fn public(value: Value) -> Value {
    let root = value.as_object();
    let items = root
        .and_then(|object| object.get("shared"))
        .cloned()
        .or_else(|| value.is_array().then_some(value))
        .map(array_values)
        .unwrap_or_default();
    Value::Object(Map::from_iter([(
        "shared".into(),
        Value::Array(items.into_iter().map(public_item).collect()),
    )]))
}

fn public_item(value: Value) -> Value {
    let object = value.as_object();
    let mut item = object.cloned().unwrap_or_default();
    let operation = operation(object.and_then(|o| o.get("operation")));
    let mut payload = object
        .and_then(|o| o.get("value"))
        .cloned()
        .filter(|value| !value.is_null())
        .unwrap_or_else(|| Value::Object(Map::new()));
    if let Some(payload_object) = payload.as_object_mut() {
        for (key, value) in &item {
            if !matches!(
                key.as_str(),
                "operation" | "category" | "value" | "id" | "evidence"
            ) && !value.is_null()
            {
                payload_object
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    let category = object
        .and_then(|o| o.get("category"))
        .and_then(loose_string)
        .filter(|v| !v.trim().is_empty())
        .or_else(|| infer_public_category(&payload))
        .unwrap_or_default();
    if category == "media_preferences" && operation != "delete" {
        if let Some(object) = payload.as_object_mut() {
            for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
                let normalized = match object.get(key) {
                    None | Some(Value::Null) => Value::Array(Vec::new()),
                    Some(Value::String(text)) if text.trim().is_empty() => Value::Array(Vec::new()),
                    Some(Value::String(text)) => Value::Array(vec![Value::String(text.clone())]),
                    Some(value) if value.is_array() => Value::Array(
                        value
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|item| item.as_str().is_none_or(|text| !text.trim().is_empty()))
                            .cloned()
                            .collect(),
                    ),
                    Some(_) => Value::Null,
                };
                object.insert(key.to_owned(), normalized);
            }
        }
    }
    item.clear();
    item.insert("operation".into(), Value::String(operation));
    item.insert("category".into(), Value::String(category));
    item.insert("value".into(), payload);
    item.insert(
        "id".into(),
        Value::String(
            object
                .and_then(|o| o.get("id"))
                .and_then(loose_string)
                .unwrap_or_default(),
        ),
    );
    item.insert(
        "evidence".into(),
        Value::String(
            object
                .and_then(|o| o.get("evidence"))
                .and_then(loose_string)
                .unwrap_or_default(),
        ),
    );
    Value::Object(item)
}

fn infer_public_category(value: &Value) -> Option<String> {
    let keys = value
        .as_object()?
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    if keys.iter().any(|key| *key == "alias" || *key == "map") {
        Some("device_aliases".into())
    } else if keys
        .iter()
        .any(|key| *key == "command" || *key == "clarify")
    {
        Some("clarification_defaults".into())
    } else if keys.iter().any(|key| {
        matches!(
            *key,
            "music_like" | "music_dislike" | "video_like" | "video_dislike"
        )
    }) {
        Some("media_preferences".into())
    } else if keys.contains(&"defaultVolumeCap") {
        Some("volume_preference".into())
    } else if keys.contains(&"locale") {
        Some("locale_preference".into())
    } else if keys.contains(&"text") {
        Some("reply_preferences".into())
    } else {
        None
    }
}

fn private(value: Value) -> Value {
    let root = value.as_object();
    let items = root
        .and_then(|object| object.get("private"))
        .cloned()
        .or_else(|| value.is_array().then_some(value))
        .map(array_values)
        .unwrap_or_default();
    Value::Object(Map::from_iter([(
        "private".into(),
        Value::Array(items.into_iter().map(private_item).collect()),
    )]))
}

fn private_item(value: Value) -> Value {
    let object = value.as_object();
    let get = |name: &str| object.and_then(|o| o.get(name));
    let validity = get("validity_date")
        .or_else(|| get("validity_days"))
        .and_then(loose_string)
        .unwrap_or_default();
    json!({
        "operation": operation(get("operation")),
        "target_ids": array_of_strings(get("target_ids").or_else(|| get("ids"))),
        "text": get("text").and_then(loose_string).unwrap_or_default(),
        "recall_triggers": array_of_strings(get("recall_triggers")),
        "validity_date": validity,
        "evidence": get("evidence").and_then(loose_string).unwrap_or_default(),
    })
}

fn dream(value: Value) -> Value {
    let mut root = value.as_object().cloned().unwrap_or_default();
    for key in ["triggers", "merges", "deletes"] {
        let normalized = root.remove(key).map(array_values).unwrap_or_default();
        root.insert(key.into(), Value::Array(normalized));
    }
    // A malformed model commonly closes the wrong array, placing a later root
    // field inside another root array. Hoist those fields while retaining any
    // residual object in its original slot. Repeat because hoisted arrays can
    // themselves contain another misplaced wrapper.
    for _ in 0..4 {
        let mut changed = false;
        let mut additions: Map<String, Value> = Map::new();
        for key in ["triggers", "merges", "deletes"] {
            let Some(items) = root.get(key).and_then(Value::as_array) else {
                continue;
            };
            let mut kept = Vec::new();
            for item in items {
                let Some(object) = item.as_object() else {
                    kept.push(item.clone());
                    continue;
                };
                let mut residual = object.clone();
                let mut extracted = false;
                for nested_key in ["triggers", "merges", "deletes"] {
                    if let Some(nested) = residual.remove(nested_key) {
                        extracted = true;
                        let target = additions
                            .entry(nested_key.to_owned())
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if let Some(target) = target.as_array_mut() {
                            target.extend(array_values(nested));
                        }
                    }
                }
                if !extracted {
                    kept.push(item.clone());
                } else {
                    changed = true;
                    if !residual.is_empty() {
                        kept.push(Value::Object(residual));
                    }
                }
            }
            root.insert(key.into(), Value::Array(kept));
        }
        if additions.is_empty() {
            break;
        }
        for (key, additive) in additions {
            let target = root.entry(key).or_insert_with(|| Value::Array(Vec::new()));
            if let Some(target) = target.as_array_mut() {
                if let Some(items) = additive.as_array() {
                    target.extend(items.iter().cloned());
                }
            }
        }
        if !changed {
            break;
        }
    }
    normalize_dream_items(&mut root);
    Value::Object(root)
}

fn normalize_dream_items(root: &mut Map<String, Value>) {
    for key in ["triggers", "merges", "deletes"] {
        let Some(items) = root.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        items.retain(Value::is_object);
        for item in items {
            let object = item.as_object().cloned().unwrap_or_default();
            let normalized = match key {
                "triggers" => json!({
                    "id": object.get("id").and_then(loose_string).unwrap_or_default(),
                    "recall_triggers": array_of_strings(object.get("recall_triggers")),
                }),
                "merges" => json!({
                    "source_ids": array_of_strings(object.get("source_ids")),
                    "text": object.get("text").and_then(loose_string).unwrap_or_default(),
                    "recall_triggers": array_of_strings(object.get("recall_triggers")),
                }),
                "deletes" => json!({
                    "id": object.get("id").and_then(loose_string).unwrap_or_default(),
                    "evidence_seqs": array_of_i64(object.get("evidence_seqs")),
                    "replacement_id": object
                        .get("replacement_id")
                        .filter(|v| !v.is_null())
                        .and_then(loose_string)
                        .filter(|v| !v.is_empty()),
                }),
                _ => continue,
            };
            *item = normalized;
        }
    }
}

fn operation(value: Option<&Value>) -> String {
    let text = value.and_then(loose_string).unwrap_or_default();
    match text.trim().to_ascii_lowercase().as_str() {
        "insert" | "add" | "create" => "insert".into(),
        "update" | "modify" | "change" => "update".into(),
        "delete" | "remove" | "forget" => "delete".into(),
        "upsert" => "upsert".into(),
        _ => "insert".into(),
    }
}

fn array_values(value: Value) -> Vec<Value> {
    match value {
        Value::Array(values) => values,
        Value::Object(_) => vec![value],
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

fn array_of_strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(values)) => values.iter().filter_map(loose_string).collect(),
        Some(value) => loose_string(value).into_iter().collect(),
        None => Vec::new(),
    }
}

fn array_of_i64(value: Option<&Value>) -> Vec<i64> {
    match value {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
            .collect(),
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .into_iter()
            .collect(),
        None => Vec::new(),
    }
}

fn loose_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}
fn loose_bool(value: &Value) -> bool {
    value.as_bool().unwrap_or_else(|| {
        value.as_str().is_some_and(|text| {
            matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "true" | "yes" | "1"
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_defaults_missing_fields_and_infers_category() {
        let value = task_output(
            "extract_public_memory",
            json!({"shared":[{"operation":"insert","value":{"alias":"宝宝房","map":"次卧"}}]}),
        );
        let item = &value["shared"][0];
        assert_eq!(item["category"], "device_aliases");
        assert_eq!(item["id"], "");
        assert_eq!(item["evidence"], "");
    }

    #[test]
    fn media_empty_strings_are_normalized_to_empty_lists() {
        let value = task_output(
            "extract_public_memory",
            json!({"shared":[{
                "operation":"insert",
                "category":"media_preferences",
                "value":{
                    "music_like":"民谣",
                    "music_dislike":"周杰伦",
                    "video_like":"",
                    "video_dislike":null
                },
                "evidence":"我喜欢民谣"
            }]}),
        );
        assert_eq!(value["shared"][0]["value"]["music_like"], json!(["民谣"]));
        assert_eq!(
            value["shared"][0]["value"]["music_dislike"],
            json!(["周杰伦"])
        );
        assert_eq!(value["shared"][0]["value"]["video_like"], json!([]));
        assert_eq!(value["shared"][0]["value"]["video_dislike"], json!([]));
    }

    #[test]
    fn media_delete_keeps_empty_delete_value() {
        let value = task_output(
            "extract_public_memory",
            json!({"shared":[{
                "operation":"delete",
                "category":"media_preferences",
                "value":{},
                "id":"c0",
                "evidence":"删除音乐偏好"
            }]}),
        );
        assert_eq!(value["shared"][0]["value"], json!({}));
    }

    #[test]
    fn private_defaults_missing_fields_and_keeps_split_operation() {
        let value = task_output(
            "extract_private_memory",
            json!({"private":[{"operation":"update","target_ids":["c0"]}]}),
        );
        assert_eq!(value["private"][0]["operation"], "update");
        assert_eq!(value["private"][0]["text"], "");
        assert_eq!(value["private"][0]["validity_date"], "");
    }

    #[test]
    fn dream_hoists_misplaced_root_arrays() {
        let value = task_output(
            "dream_consolidate",
            json!({
                "triggers":[{"id":"c0","recall_triggers":["健康"]},{"merges":[],"deletes":[]}],
                "merges":[{"source_ids":["c0","c1"],"text":"合并","recall_triggers":[]},{"deletes":[]}],
            }),
        );
        assert_eq!(value["triggers"].as_array().unwrap().len(), 1);
        assert_eq!(value["merges"].as_array().unwrap().len(), 1);
        assert_eq!(value["deletes"], json!([]));
    }

    #[test]
    fn dream_hoists_nested_deletes_without_rewriting_invalid_merge() {
        let value = task_output(
            "dream_consolidate",
            json!({
                "triggers":[],
                "merges":[
                    {"source_ids":["c0"],"text":"用户是中学教师","recall_triggers":[]},
                    {"deletes":[{"id":"c0","evidence_seqs":[3]}]}
                ]
            }),
        );
        assert_eq!(value["merges"].as_array().unwrap().len(), 1);
        assert_eq!(value["merges"][0]["source_ids"], json!(["c0"]));
        assert_eq!(value["deletes"].as_array().unwrap().len(), 1);
        assert_eq!(value["deletes"][0]["id"], "c0");
    }
}

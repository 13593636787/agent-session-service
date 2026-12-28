use crate::contract::MEMORY_TEXT_BYTES;
use serde_json::{json, Map, Value};

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    let cleaned = s.replace('\0', "");
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim().to_owned()
}

fn normalize_category(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "device_alias" | "device_aliases" => "device_aliases".into(),
        "clarification_default" | "clarification_defaults" => "clarification_defaults".into(),
        "media_preference" | "media_preferences" => "media_preferences".into(),
        "volume_preference" | "volume_preferences" => "volume_preference".into(),
        "locale_preference" | "locale_preferences" | "language_preference" => {
            "locale_preference".into()
        }
        "reply_preference" | "reply_preferences" | "response_preferences" => {
            "reply_preferences".into()
        }
        other => other.to_owned(),
    }
}

fn normalize_volume_cap(value: &Value) -> Option<String> {
    if let Some(n) = value.as_u64() {
        return (n <= 100).then(|| n.to_string());
    }
    if let Some(f) = value.as_f64() {
        if f.is_finite() && (0.0..=100.0).contains(&f) && (f - f.round()).abs() < 1e-6 {
            return Some((f.round() as u8).to_string());
        }
        return None;
    }
    let text = value.as_str()?;
    let trimmed = text.trim().trim_end_matches(['%', '％']).trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<u8>()
        .ok()
        .filter(|v| *v <= 100)
        .map(|v| v.to_string())
}

fn is_empty_value_field(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            trimmed.is_empty()
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "none" | "null" | "n/a" | "empty" | "无" | "空" | "清空"
                )
        }
        Some(Value::Array(arr)) => arr.is_empty(),
        Some(Value::Object(obj)) => obj.is_empty(),
        _ => false,
    }
}

fn is_permanent_validity_sentinel(raw: &str) -> bool {
    let folded = crate::text_norm::fold_for_search(raw.trim());
    matches!(
        folded.as_str(),
        "" | "永久"
            | "长期"
            | "长期有效"
            | "永久有效"
            | "无"
            | "无期限"
            | "不限"
            | "permanent"
            | "permanently"
            | "forever"
            | "none"
            | "null"
            | "n/a"
            | "na"
            | "never"
            | "indefinite"
            | "no expiry"
            | "no expiration"
            | "dauerhaft"
            | "unbegrenzt"
            | "keine"
            | "kein"
            | "permanente"
            | "nessuna"
            | "nessuno"
            | "aucune"
            | "aucun"
            | "illimite"
            | "ninguna"
            | "ninguno"
            | "indefinido"
            | "sin vencimiento"
    )
}

fn normalize_public_payload(category: &str, payload: &mut Value, operation: &str) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    let alias_rename = |obj: &mut Map<String, Value>, target: &str, aliases: &[&str]| {
        if !obj.contains_key(target) {
            for alias in aliases {
                if let Some(val) = obj.remove(*alias) {
                    if !val.is_null() {
                        obj.insert(target.to_owned(), val);
                        break;
                    }
                }
            }
        }
    };
    match category {
        "device_aliases" => {
            alias_rename(obj, "alias", &["name", "from", "nickname"]);
            alias_rename(obj, "map", &["target", "device", "room", "mapped_to", "to"]);
            for key in ["alias", "map"] {
                if let Some(val) = obj.get(key).and_then(loose_string) {
                    obj.insert(key.to_owned(), Value::String(truncate_utf8(&val, 512)));
                }
            }
            obj.retain(|k, _| matches!(k.as_str(), "alias" | "map"));
        }
        "clarification_defaults" => {
            alias_rename(obj, "command", &["trigger", "phrase", "cmd", "utterance"]);
            alias_rename(
                obj,
                "clarify",
                &["default", "action", "target", "meaning", "resolution"],
            );
            for key in ["command", "clarify"] {
                if let Some(val) = obj.get(key).and_then(loose_string) {
                    obj.insert(key.to_owned(), Value::String(truncate_utf8(&val, 512)));
                }
            }
            obj.retain(|k, _| matches!(k.as_str(), "command" | "clarify"));
        }
        "reply_preferences" => {
            alias_rename(obj, "text", &["style", "preference", "rule", "content"]);
            if let Some(val) = obj.get("text").and_then(loose_string) {
                obj.insert("text".to_owned(), Value::String(truncate_utf8(&val, 512)));
            }
            obj.retain(|k, _| k == "text");
        }
        "volume_preference" => {
            alias_rename(
                obj,
                "defaultVolumeCap",
                &[
                    "default_volume_cap",
                    "volumeCap",
                    "volume_cap",
                    "cap",
                    "max_volume",
                    "maxVolume",
                    "volume",
                ],
            );
            if let Some(val) = obj.get("defaultVolumeCap").and_then(normalize_volume_cap) {
                obj.insert("defaultVolumeCap".to_owned(), Value::String(val));
            }
            obj.retain(|k, _| k == "defaultVolumeCap");
        }
        "locale_preference" => {
            alias_rename(obj, "locale", &["lang", "language"]);
            if let Some(raw) = obj.get("locale").and_then(loose_string) {
                if let Some(lang) = crate::lang::Lang::parse_relaxed(&raw) {
                    obj.insert("locale".to_owned(), Value::String(lang.as_str().to_owned()));
                } else {
                    obj.insert("locale".to_owned(), Value::String(truncate_utf8(&raw, 64)));
                }
            }
            obj.retain(|k, _| k == "locale");
        }
        "media_preferences" if operation != "delete" => {
            for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
                let normalized = match obj.get(key) {
                    None | Some(Value::Null) => Value::Array(Vec::new()),
                    Some(Value::String(text)) if text.trim().is_empty() => Value::Array(Vec::new()),
                    Some(Value::String(text)) => {
                        Value::Array(vec![Value::String(truncate_utf8(text, 256))])
                    }
                    Some(value) if value.is_array() => Value::Array(
                        value
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|item| {
                                loose_string(item)
                                    .map(|s| truncate_utf8(&s, 256))
                                    .filter(|s| !s.is_empty())
                                    .map(Value::String)
                            })
                            .take(64)
                            .collect(),
                    ),
                    Some(_) => Value::Array(Vec::new()),
                };
                obj.insert(key.to_owned(), normalized);
            }
            obj.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "music_like" | "music_dislike" | "video_like" | "video_dislike"
                )
            });
        }
        _ => {}
    }
}

fn public_required_value_empty(category: &str, payload: &Value) -> bool {
    let Some(obj) = payload.as_object() else {
        return true;
    };
    match category {
        "clarification_defaults" => is_empty_value_field(obj.get("clarify")),
        "device_aliases" => is_empty_value_field(obj.get("map")),
        "volume_preference" => is_empty_value_field(obj.get("defaultVolumeCap")),
        "locale_preference" => is_empty_value_field(obj.get("locale")),
        "reply_preferences" => is_empty_value_field(obj.get("text")),
        "media_preferences" => ["music_like", "music_dislike", "video_like", "video_dislike"]
            .iter()
            .all(|k| is_empty_value_field(obj.get(*k))),
        _ => false,
    }
}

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
            if let Some(object) = value.as_object() {
                if object.is_empty() || object.contains_key("ids") {
                    let ids = object
                        .get("ids")
                        .map(|v| array_of_strings(Some(v)))
                        .unwrap_or_default();
                    return json!({"ids": ids});
                }
            }
            value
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
        .map(|v| normalize_category(&v))
        .filter(|v| !v.is_empty())
        .or_else(|| infer_public_category(&payload))
        .unwrap_or_default();
    normalize_public_payload(&category, &mut payload, &operation);
    let id_value = object
        .and_then(|o| o.get("id"))
        .and_then(loose_string)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let empty_update = operation == "update"
        && !id_value.is_empty()
        && public_required_value_empty(&category, &payload);
    let (operation, payload) = if empty_update {
        ("delete".to_owned(), Value::Object(Map::new()))
    } else {
        (operation, payload)
    };
    item.clear();
    item.insert("operation".into(), Value::String(operation));
    item.insert("category".into(), Value::String(category));
    item.insert("value".into(), payload);
    item.insert("id".into(), Value::String(id_value));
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
    } else if keys.iter().any(|key| {
        matches!(
            *key,
            "defaultVolumeCap" | "default_volume_cap" | "volumeCap" | "volume_cap"
        )
    }) {
        Some("volume_preference".into())
    } else if keys
        .iter()
        .any(|key| matches!(*key, "locale" | "language"))
    {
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
    let raw_validity = get("validity_date")
        .or_else(|| get("validity_days"))
        .and_then(loose_string)
        .unwrap_or_default();
    let validity = if is_permanent_validity_sentinel(&raw_validity) {
        String::new()
    } else {
        raw_validity.trim().to_owned()
    };
    let text = get("text")
        .and_then(loose_string)
        .map(|s| truncate_utf8(&s, MEMORY_TEXT_BYTES))
        .unwrap_or_default();
    let target_ids = array_of_strings(
        get("target_ids")
            .or_else(|| get("ids"))
            .or_else(|| get("target_id"))
            .or_else(|| get("id")),
    )
    .into_iter()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>();
    json!({
        "operation": operation(get("operation")),
        "target_ids": target_ids,
        "text": text,
        "recall_triggers": normalize_trigger_list(get("recall_triggers")),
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
                    let is_trigger_alias = key == "triggers"
                        && nested_key == "triggers"
                        && (residual.contains_key("id")
                            || residual.contains_key("target_id")
                            || residual.get(nested_key).is_some_and(|v| {
                                v.as_array()
                                    .is_some_and(|arr| arr.iter().all(|e| !e.is_object()))
                            }));
                    if is_trigger_alias {
                        continue;
                    }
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
                    "id": object
                        .get("id")
                        .or_else(|| object.get("target_id"))
                        .and_then(loose_string)
                        .map(|s| s.trim().to_owned())
                        .unwrap_or_default(),
                    "recall_triggers": normalize_trigger_list(
                        object
                            .get("recall_triggers")
                            .or_else(|| object.get("triggers"))
                    ),
                }),
                "merges" => {
                    let mut source_ids = Vec::new();
                    for raw in array_of_strings(
                        object
                            .get("source_ids")
                            .or_else(|| object.get("ids")),
                    ) {
                        let trimmed = raw.trim().to_owned();
                        if !trimmed.is_empty() && !source_ids.contains(&trimmed) {
                            source_ids.push(trimmed);
                        }
                    }
                    json!({
                        "source_ids": source_ids,
                        "text": object
                            .get("text")
                            .and_then(loose_string)
                            .map(|s| truncate_utf8(&s, MEMORY_TEXT_BYTES))
                            .unwrap_or_default(),
                        "recall_triggers": normalize_trigger_list(object.get("recall_triggers")),
                    })
                }
                "deletes" => json!({
                    "id": object
                        .get("id")
                        .or_else(|| object.get("target_id"))
                        .and_then(loose_string)
                        .map(|s| s.trim().to_owned())
                        .unwrap_or_default(),
                    "evidence_seqs": array_of_i64(
                        object
                            .get("evidence_seqs")
                            .or_else(|| object.get("seqs"))
                            .or_else(|| object.get("evidence_seq"))
                    ),
                    "replacement_id": object
                        .get("replacement_id")
                        .filter(|v| !v.is_null())
                        .and_then(loose_string)
                        .map(|s| s.trim().to_owned())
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
    let trimmed = text.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "" | "insert" | "add" | "create" | "set" => "insert".into(),
        "update" | "modify" | "change" | "edit" | "replace" => "update".into(),
        "delete" | "remove" | "forget" | "clear" | "reset" | "cancel" | "unset" => "delete".into(),
        "upsert" => "upsert".into(),
        _ => trimmed,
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

fn normalize_trigger_list(value: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in array_of_strings(value) {
        if raw.contains(r#"",""#) {
            for part in raw.split(r#"",""#) {
                let cleaned = part.trim().trim_matches('"').trim_matches('\\').trim();
                if !cleaned.is_empty() {
                    out.push(cleaned.to_owned());
                }
            }
        } else {
            out.push(raw);
        }
    }
    out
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

    #[test]
    fn downgrades_empty_required_field_update_to_delete_across_all_categories() {
        let cases = [
            json!({"operation":"update","category":"clarification_defaults","id":"c0","value":{"command":"allume la lumière"},"evidence":"demande-moi d'abord"}),
            json!({"operation":"update","category":"device_aliases","id":"c0","value":{"alias":"veranda"},"evidence":"stop calling it veranda"}),
            json!({"operation":"update","category":"volume_preference","id":"c0","value":{},"evidence":"lift volume cap"}),
            json!({"operation":"update","category":"locale_preference","id":"c0","value":{"locale":""},"evidence":"reset locale"}),
            json!({"operation":"update","category":"reply_preferences","id":"c0","value":{"text":"  "},"evidence":"no style preference"}),
            json!({"operation":"update","category":"media_preferences","id":"c0","value":{"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]},"evidence":"clear media"}),
        ];
        for case in cases {
            let value = task_output("extract_public_memory", json!({"shared":[case]}));
            assert_eq!(value["shared"][0]["operation"], "delete");
            assert_eq!(value["shared"][0]["value"], json!({}));
        }
    }

    #[test]
    fn normalizes_locale_names_volume_percent_and_permanent_validity_sentinels() {
        let pub_out = task_output(
            "extract_public_memory",
            json!({"shared":[
                {"operation":"insert","category":"locale_preference","value":{"locale":"français"},"evidence":"parle en français"},
                {"operation":"insert","category":"volume_preference","value":{"cap":"35%"},"evidence":"cap 35%"}
            ]}),
        );
        assert_eq!(pub_out["shared"][0]["value"]["locale"], "fr");
        assert_eq!(pub_out["shared"][1]["value"]["defaultVolumeCap"], "35");

        let priv_out = task_output(
            "extract_private_memory",
            json!({"private":[
                {"operation":"insert","text":"User lives in Lyon","validity_date":"permanent","evidence":"I live in Lyon"}
            ]}),
        );
        assert_eq!(priv_out["private"][0]["validity_date"], "");
    }

    #[test]
    fn splits_escaped_comma_joined_recall_triggers() {
        let priv_out = task_output(
            "extract_private_memory",
            json!({"private":[{
                "operation":"insert",
                "text":"Check dentist",
                "recall_triggers":[r#"soins dentaires","clinique","famille"#],
                "validity_date":"",
                "evidence":"Check dentist"
            }]}),
        );
        assert_eq!(
            priv_out["private"][0]["recall_triggers"],
            json!(["soins dentaires", "clinique", "famille"])
        );
    }
}

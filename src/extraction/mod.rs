mod evidence;
pub mod private;
pub mod public;

use crate::error::Error;
use serde_json::{json, Value};

#[derive(Debug)]
struct ValidationDetail {
    code: &'static str,
    location: String,
    problem: String,
    how_to_fix: String,
    valid_ids: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct ValidationFailure {
    pub error: Error,
    detail: Box<ValidationDetail>,
}

impl ValidationFailure {
    pub(crate) fn new(
        error: Error,
        code: &'static str,
        location: impl Into<String>,
        problem: impl Into<String>,
        how_to_fix: impl Into<String>,
        valid_ids: Vec<String>,
    ) -> Self {
        Self {
            error,
            detail: Box::new(ValidationDetail {
                code,
                location: location.into(),
                problem: problem.into(),
                how_to_fix: how_to_fix.into(),
                valid_ids,
            }),
        }
    }

    pub(crate) fn code(&self) -> &'static str {
        self.detail.code
    }

    pub(crate) fn to_diagnostic_json(
        &self,
        attempt: usize,
        original_output: &Value,
        schema_error: Option<String>,
    ) -> Value {
        let mut diag = json!({
            "original_error": self.error.to_string(),
            "error_code": self.detail.code,
            "location": self.detail.location,
            "problem": self.detail.problem,
            "how_to_fix": self.detail.how_to_fix,
            "repair_hint": self.detail.how_to_fix,
            "original_output": original_output.clone(),
            "attempt": attempt,
        });
        if let Some(obj) = diag.as_object_mut() {
            if let Some(se) = schema_error {
                obj.insert("schema_error".into(), Value::String(se));
            }
            if !self.detail.valid_ids.is_empty() {
                obj.insert(
                    "valid_ids".into(),
                    Value::Array(
                        self.detail
                            .valid_ids
                            .iter()
                            .take(40)
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
            }
        }
        diag
    }
}

pub(crate) fn schema_error(public: bool, value: &serde_json::Value) -> Option<String> {
    let error = if public {
        serde_json::from_value::<public::Extraction>(value.clone()).err()
    } else {
        serde_json::from_value::<private::Extraction>(value.clone()).err()
    }?;
    let detail = error.to_string();
    let mut end = detail.len().min(512);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    Some(detail[..end].to_owned())
}

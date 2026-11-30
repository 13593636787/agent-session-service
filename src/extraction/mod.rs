//! Public and private extraction have disjoint schemas and ownership checks.
mod evidence;
pub mod private;
pub mod public;

/// Schema detail is returned only to the corrective model request in memory.
/// HTTP responses and logs retain the stable non-sensitive error code.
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

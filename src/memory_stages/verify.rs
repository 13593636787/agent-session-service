//! Verification batches bound both input repetition and model output IDs.
use super::*;
use std::collections::BTreeSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verified {
    accepted_ids: Vec<String>,
}
pub async fn check(
    model: &dyn Model,
    pairs: Vec<Value>,
    require_all_facts: bool,
    retained: Vec<String>,
    deadline: Instant,
) -> Result<()> {
    for batch in pairs.chunks(8) {
        let output: Verified = serde_json::from_value(
            call(
                model,
                "note_verify",
                json!({"pairs":batch,"require_all_facts":require_all_facts,
                "require_key_facts":true,"retained":retained}),
                deadline,
            )
            .await?,
        )?;
        let accepted = output
            .accepted_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let expected = batch
            .iter()
            .map(|p| p["id"].as_str().ok_or(Error::ModelOutput))
            .collect::<Result<BTreeSet<_>>>()?;
        if accepted.len() != output.accepted_ids.len() || accepted != expected {
            return Err(Error::Invalid("semantic_verification_failed"));
        }
    }
    Ok(())
}

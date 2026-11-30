//! Restore a model's ellipsis quote only by exact ordered alignment in one source.
//! No text is inferred: the returned value is a contiguous original-message slice.
use crate::error::{Error, Result};

pub(super) fn restore_private(evidence: &str, sources: &[&str]) -> Result<String> {
    if let Ok(exact) = crate::shared::restore_evidence(evidence, sources) {
        return Ok(exact);
    }
    let normalized = evidence.replace("...", "…");
    let parts = normalized
        .split('…')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if !(2..=8).contains(&parts.len()) || parts.iter().any(|p| p.chars().count() < 2) {
        return Err(Error::Invalid("private_evidence_not_verbatim"));
    }
    let mut best: Option<&str> = None;
    let mut ambiguous = false;
    for source in sources {
        for (start, _) in source.match_indices(parts[0]) {
            let mut end = start + parts[0].len();
            let mut complete = true;
            for part in &parts[1..] {
                if let Some(offset) = source[end..].find(part) {
                    end += offset + part.len();
                } else {
                    complete = false;
                    break;
                }
            }
            if !complete || end - start > 2048 {
                continue;
            }
            let candidate = &source[start..end];
            match best {
                None => {
                    best = Some(candidate);
                    ambiguous = false;
                }
                Some(old) if candidate.len() < old.len() => {
                    best = Some(candidate);
                    ambiguous = false;
                }
                Some(old) if candidate.len() == old.len() && candidate != old => ambiguous = true,
                _ => {}
            }
        }
    }
    if ambiguous {
        return Err(Error::Invalid("private_evidence_ambiguous"));
    }
    best.map(str::to_owned)
        .ok_or(Error::Invalid("private_evidence_not_verbatim"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restores_only_contiguous_ordered_source_and_preserves_qualifiers() {
        let source = "用户将档案存入北柜，但临时照片例外，每月复核一次";
        assert_eq!(
            restore_private("用户将档案存入北柜...每月复核一次", &[source]).unwrap(),
            source
        );
        assert!(restore_private("每月复核一次...用户将档案存入北柜", &[source]).is_err());
        assert!(restore_private(
            "用户将档案存入北柜...每月复核一次",
            &["用户将档案存入北柜", "每月复核一次"]
        )
        .is_err());
    }
    #[test]
    fn ambiguity_missing_fragments_and_oversized_spans_are_rejected() {
        assert!(restore_private("开始…结束", &["开始甲结束", "开始乙结束"]).is_err());
        assert!(restore_private("开始…编造", &["开始甲结束"]).is_err());
        assert!(restore_private("开始…结束", &[&format!("开始{}结束", "字".repeat(800))]).is_err());
        assert_eq!(
            restore_private("开始…结束", &["开始重复。开始短结束"]).unwrap(),
            "开始短结束"
        );
    }
}

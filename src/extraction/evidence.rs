use crate::error::{Error, Result};

fn match_ordered_parts<'a>(parts: &[&str], sources: &[&'a str], folded: bool) -> Result<String> {
    let mut best: Option<&'a str> = None;
    let mut ambiguous = false;
    let folded_parts: Vec<String> = if folded {
        parts
            .iter()
            .map(|p| crate::shared::evidence_folded_spans(p).0)
            .collect()
    } else {
        Vec::new()
    };
    if folded && folded_parts.iter().any(|p| p.chars().count() < 2) {
        return Err(Error::Invalid("private_evidence_not_verbatim"));
    }
    for source in sources {
        if !folded {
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
                update_best(candidate, &mut best, &mut ambiguous);
            }
        } else {
            let (folded_src, spans) = crate::shared::evidence_folded_spans(source);
            for (f_start, _) in folded_src.match_indices(folded_parts[0].as_str()) {
                let mut f_end = f_start + folded_parts[0].len();
                let mut complete = true;
                for part in &folded_parts[1..] {
                    if let Some(offset) = folded_src[f_end..].find(part.as_str()) {
                        f_end += offset + part.len();
                    } else {
                        complete = false;
                        break;
                    }
                }
                if !complete {
                    continue;
                }
                let first_char = folded_src[..f_start].chars().count();
                let total_chars = folded_src[f_start..f_end].chars().count();
                let (Some(&(orig_start, _)), Some(&(_, orig_end))) = (
                    spans.get(first_char),
                    spans.get(first_char + total_chars.saturating_sub(1)),
                ) else {
                    continue;
                };
                if orig_end - orig_start > 2048 {
                    continue;
                }
                let candidate = &source[orig_start..orig_end];
                update_best(candidate, &mut best, &mut ambiguous);
            }
        }
    }
    if ambiguous {
        return Err(Error::Invalid("private_evidence_ambiguous"));
    }
    best.map(str::to_owned)
        .ok_or(Error::Invalid("private_evidence_not_verbatim"))
}

fn update_best<'a>(candidate: &'a str, best: &mut Option<&'a str>, ambiguous: &mut bool) {
    match *best {
        None => {
            *best = Some(candidate);
            *ambiguous = false;
        }
        Some(old) if candidate.len() < old.len() => {
            *best = Some(candidate);
            *ambiguous = false;
        }
        Some(old) if candidate.len() == old.len() && candidate != old => *ambiguous = true,
        _ => {}
    }
}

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
    match match_ordered_parts(&parts, sources, false) {
        Ok(found) => Ok(found),
        Err(Error::Invalid("private_evidence_ambiguous")) => {
            Err(Error::Invalid("private_evidence_ambiguous"))
        }
        Err(_) => match_ordered_parts(&parts, sources, true),
    }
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
    fn restores_diacritics_and_curly_quotes_verbatim() {
        let fr = "J’ai une allergie sévère aux arachides à la maison.";
        assert_eq!(
            restore_private("J'ai une allergie severe aux arachides", &[fr]).unwrap(),
            "J’ai une allergie sévère aux arachides"
        );
        let es = "¿Mañana tenemos reunión en España?";
        assert_eq!(
            restore_private("Manana tenemos reunion en Espana?", &[es]).unwrap(),
            "Mañana tenemos reunión en España?"
        );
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

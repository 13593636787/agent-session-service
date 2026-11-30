"""Bounded fidelity checks on compressed history, independent of fresh appends.

Fixture fact groups, numeric tokens and unsupported qualifiers are probes, not
a general semantic equivalence judge. Expectations must come from source data.
"""
import re


def refinement_contains(summary, required):
    """An older note cannot substitute for facts lost from this turn's refinement."""
    current = [item['text'] for item in summary['document']['refined']
               if item['last_seq'] == summary['through_seq']]
    return bool(current) and all(term in '\n'.join(current) for term in required)


def compression_fidelity(source, summary, required_groups=(), forbidden=()):
    source_numbers = set(re.findall(r"\d+(?::\d+|\.\d+)?", source))
    output_numbers = set(re.findall(r"\d+(?::\d+|\.\d+)?", summary))
    paragraphs = [p for p in summary.splitlines() if p.strip()]
    missing = [group for group in required_groups
               if not any(all(term in paragraph for term in group) for paragraph in paragraphs)]
    introduced = [term for term in forbidden
                  if term.casefold() in summary.casefold() and term.casefold() not in source.casefold()]
    return {"passed": not missing and not introduced and not (output_numbers - source_numbers),
            "missing_fact_groups": missing,
            "introduced_qualifiers": introduced,
            "introduced_numeric_tokens": sorted(output_numbers - source_numbers),
            "scope": "fixture fact groups, numeric tokens, unsupported qualifiers; not full semantic proof"}

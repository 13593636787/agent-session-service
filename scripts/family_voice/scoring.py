"""Conservative literal screening, never presented as human semantic accuracy."""
from collections import Counter, defaultdict
import math
import re
import unicodedata


def normalize(text):
    return unicodedata.normalize("NFKC", text).casefold()


def tokens(text):
    return re.findall(r"[\u3400-\u9fff]|[^\W_]+", normalize(text), re.UNICODE)


def f1(prediction, reference):
    a, b = Counter(tokens(prediction)), Counter(tokens(reference))
    common = sum((a & b).values())
    return 2 * common / (sum(a.values()) + sum(b.values())) if a and b else 0.0


def screen(text, groups, forbidden):
    value = normalize(text)
    return {"missing_groups": [g for g in groups if not any(normalize(t) in value for t in g)],
            "forbidden_claim_hits": [t for t in forbidden if normalize(t) in value]}


def score_probe(probe, result):
    expected = probe["expected"]
    text = result.get("answer", "")
    quality = screen(text, expected["required_groups"], expected["forbidden_claims"])
    cited = set(result.get("evidence_turn_ids", []))
    gold = {ref["turn_id"] for ref in expected["evidence"]}
    available = set(result.get("available_turn_ids", []))
    quality.update({"token_f1_proxy": f1(text, expected["reference_answer"]),
                    "disposition_correct": result.get("disposition") == expected["disposition"],
                    "unsupported_citations": sorted(cited - available),
                    "evidence_citation_recall": len(cited & gold) / len(gold) if gold else None,
                    "evidence_citation_precision": len(cited & gold) / len(cited) if cited and gold else None})
    quality["literal_screen_pass"] = bool(text.strip()) and quality["disposition_correct"] and not any(
        quality[k] for k in ("missing_groups", "forbidden_claim_hits", "unsupported_citations"))
    quality["system_ok"] = result.get("status") == "ok" and not result.get("degraded", False) and not result.get("maintenance_failed", False)
    quality["usable_screen_pass"] = quality["literal_screen_pass"] and quality["system_ok"]
    quality["human_semantic_review"] = "pending"
    return quality


def latency(values):
    values = sorted(v for v in values if isinstance(v, (int, float)) and math.isfinite(v) and v >= 0)
    if not values:
        return {"n": 0}
    return {"n": len(values), "mean_ms": round(sum(values) / len(values), 2),
            "p50_ms": values[math.ceil(len(values) * .5) - 1],
            "p95_ms": values[math.ceil(len(values) * .95) - 1], "max_ms": values[-1]}


def summarize(probes, observations):
    identifiers = {p["probe_id"] for p in probes}
    by_id = {}
    for row in observations:
        ident = row["probe_id"]
        if ident in by_id or ident not in identifiers:
            raise ValueError("duplicate_or_unknown_observation:" + ident)
        by_id[ident] = row
    results, categories = [], defaultdict(list)
    for probe in probes:
        row = by_id.get(probe["probe_id"], {"status": "missing"})
        value = {"probe_id": probe["probe_id"], "category": probe["category"], **score_probe(probe, row)}
        results.append(value)
        categories[probe["category"]].append(value)
    channels = defaultdict(list)
    for row in observations:
        for name, elapsed in row.get('channel_ms', {}).items():
            channels[name].append(elapsed)
    return {"expected_probes": len(probes), "observed": len(by_id), "missing": len(probes) - len(by_id),
            "literal_screen_pass": sum(r["literal_screen_pass"] for r in results),
            "usable_screen_pass": sum(r["usable_screen_pass"] for r in results),
            "categories": {k: {"n": len(v), "usable_screen_pass": sum(r["usable_screen_pass"] for r in v)} for k, v in categories.items()},
            "latency": {field: latency([r.get(field) for r in observations]) for field in ("context_ms", "reader_ms", "total_ms")},
            "channel_latency": {name: latency(values) for name, values in channels.items()},
            "degraded": sum(r.get('degraded', False) for r in observations),
            "maintenance_failed": sum(r.get('maintenance_failed', False) for r in observations),
            "budget_omitted_items": sum(r.get('omitted_evidence_items', 0) for r in observations),
            "human_semantic_accuracy": None, "rows": results}

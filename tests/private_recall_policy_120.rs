use agent_session_service::private_policy::PrivatePolicy;
use serde_json::Value;

#[test]
fn private_skip_recall_contract_has_no_expected_false_interception() {
    let policy = PrivatePolicy::parse(include_str!("../config/private_policy.toml")).unwrap();
    let cases = include_str!("../evaluation/private_recall_policy_120.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 120);
    let mut failures = vec![];
    for case in cases {
        let query = case["query"].as_str().unwrap();
        let expected = case["expected_skip"].as_bool().unwrap();
        let actual = policy.skip_recall(query);
        if actual != expected {
            failures.push(format!(
                "{}: {query:?} expected_skip={expected} actual={actual}",
                case["id"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn private_recall_quality_queries_are_not_prefetched_as_noise() {
    let policy = PrivatePolicy::parse(include_str!("../config/private_policy.toml")).unwrap();
    let cases = include_str!("../evaluation/private_recall_quality_60.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 60);
    let skipped = cases
        .iter()
        .filter(|case| policy.skip_recall(case["query"].as_str().unwrap()))
        .map(|case| case["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(
        skipped.is_empty(),
        "quality queries skipped as noise: {skipped:?}"
    );
}

#[test]
fn passthrough_negative_fixture_is_never_skipped_by_policy() {
    let policy = PrivatePolicy::parse(include_str!("../config/private_policy.toml")).unwrap();
    let cases = include_str!("../evaluation/private_recall_passthrough_negative_60.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 60);
    let skipped = cases
        .iter()
        .filter(|case| policy.skip_recall(case["query"].as_str().unwrap()))
        .map(|case| case["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(
        skipped.is_empty(),
        "passthrough negatives were skipped: {skipped:?}"
    );
}

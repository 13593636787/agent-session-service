use agent_session_service::private_policy::PrivatePolicy;
use serde_json::Value;

#[test]
fn private_recall_never_false_intercepts_personal_queries_as_pure_noise() {
    let policy = PrivatePolicy::defaults().unwrap();
    let cases = include_str!("../evaluation/modules/private_recall_policy_120.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 120);
    let mut failures = vec![];
    for case in cases {
        let query = case["query"].as_str().unwrap();
        let expected_skip = case["expected_skip"].as_bool().unwrap();
        if !expected_skip && policy.noise_only(query) {
            failures.push(format!(
                "{}: {query:?} falsely classified as pure noise",
                case["id"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn private_recall_quality_queries_are_not_classified_as_noise() {
    let policy = PrivatePolicy::defaults().unwrap();
    let cases = include_str!("../evaluation/modules/private_recall_quality_60.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 60);
    let noisy = cases
        .iter()
        .filter(|case| policy.noise_only(case["query"].as_str().unwrap()))
        .map(|case| case["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(
        noisy.is_empty(),
        "quality queries classified as noise: {noisy:?}"
    );
}

#[test]
fn passthrough_negative_fixture_is_never_classified_as_noise() {
    let policy = PrivatePolicy::defaults().unwrap();
    let cases = include_str!("../evaluation/anti_overfit/recall_passthrough_negative_60.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 60);
    let noisy = cases
        .iter()
        .filter(|case| policy.noise_only(case["query"].as_str().unwrap()))
        .map(|case| case["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(
        noisy.is_empty(),
        "passthrough negatives classified as noise: {noisy:?}"
    );
}

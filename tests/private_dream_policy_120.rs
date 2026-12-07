use agent_session_service::private_policy::PrivatePolicy;
use serde_json::Value;

fn fixture(path: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn private_prefilter_and_postfilter_cover_all_120_cases() {
    let policy = PrivatePolicy::parse(include_str!("../config/private_policy.toml")).unwrap();
    let cases = fixture("evaluation/private_memory_120.jsonl");
    assert_eq!(cases.len(), 120);
    let mut failures = vec![];
    for case in cases {
        let text = case["input"]["messages"][0]["content"].as_str().unwrap();
        let admits_text = case["expected"]
            .get("admits_text")
            .and_then(Value::as_str)
            .unwrap_or(text);
        let no_information = case["expected"]["no_information"].as_bool().unwrap();
        let admits = case["expected"]["admits"].as_bool().unwrap();
        if policy.no_information(text) != no_information {
            failures.push(format!(
                "{} prefilter expected {no_information} got {}",
                case["id"],
                policy.no_information(text)
            ));
        }
        if policy.admits(admits_text) != admits {
            failures.push(format!(
                "{} postfilter expected {admits} got {}",
                case["id"],
                policy.admits(admits_text)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn private_and_dream_fixture_ids_and_shapes_are_unique_and_bounded() {
    for (path, expected_len) in [
        ("evaluation/private_memory_120.jsonl", 120),
        ("evaluation/dream_120.jsonl", 120),
    ] {
        let cases = fixture(path);
        assert_eq!(cases.len(), expected_len, "{path}");
        let ids = cases
            .iter()
            .map(|case| case["id"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids.len(), expected_len, "{path}");
        for case in cases {
            let input = &case["input"];
            assert!(input["lang"].as_str().is_some(), "{}", case["id"]);
            if path.contains("private_memory") {
                assert!(input["messages"].as_array().is_some_and(|v| !v.is_empty()));
            } else {
                assert!(input["dialogue"].as_array().is_some());
                assert!(input["memory"].as_array().is_some());
            }
        }
    }
}

use agent_session_service::private_policy::rules;

#[test]
fn private_policy_blocks_only_pure_phatic_noise_and_never_false_kills_budgets_or_commands() {
    let rules = rules().unwrap();
    for noise in ["你好", "谢谢，晚安！", "好的，收到。", "Good morning!", "Merci beaucoup"] {
        assert!(rules.noise_only(noise), "{noise}");
        assert!(rules.no_information(noise), "{noise}");
    }
    for pass in [
        "打开卧室灯",
        "把灯总预算调到三十万。",
        "把装修总预算调到三十万。",
        "把股票止损线调到150。",
        "把信用卡境外支付关闭。",
        "开始装修厨房。",
        "开销主要在改造厨房。",
        "开关备用盒在玄关。",
        "我的项目预算是多少",
        "之前的旅游计划",
        "我住在哪里",
        "播放上次推荐的音乐",
    ] {
        assert!(!rules.noise_only(pass), "{pass}");
        assert!(!rules.no_information(pass), "{pass}");
    }
}

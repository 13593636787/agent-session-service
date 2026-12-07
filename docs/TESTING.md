# 单层记忆测试与复现

## 离线合同

项目根目录执行：

```sh
cargo fmt --all -- --check
cargo test --locked -- --test-threads=4
cargo clippy --all-targets --locked -- -D warnings
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo build --release --locked
```

默认不访问NAS。覆盖public六类、UDS身份、上下文、笔记、消息FIFO、dead队列、单层200容量、候选去重、提取全量输入、独立Dream、合并统计、游标分页重启、CAS及旧库迁移。`tests/legacy_v1/`只保存三层专属历史合同，不能用于当前版本验收。

## NAS真实模型质量

当前固定用例在 `evaluation/single_memory_v2.json`。准备本地模型代理：

```sh
python3 scripts/model_proxy.py \
  --env-file "$HA_ENV_FILE" \
  --socket /tmp/session-v2-model.sock \
  --ready-file /tmp/session-v2-model.json \
  --known-hosts data/model-known-hosts \
  --timeout 90
```

另一个终端运行：

```sh
SESSION_V2_MODEL_READY=/tmp/session-v2-model.json \
SESSION_V2_REPORT=reports/single-memory-v2/live.json \
cargo test --test single_memory_live nas_extract_dream_recall_quality -- --ignored --nocapture --test-threads=1
```

该测试串行调用实际Qwen，经生产QwenModel、Maintenance、Store与Recall执行；并非仅检查模型输出字符串。每例独立SQLite分区，固定提取/整理输入。召回每例填满200条（有目标事实与干扰事实），记录正确性、降级、候选数量和总延迟。

测试框架正常完成不表示语义全对：质量结果以报告的每例passed/errors为准。程序崩溃/连接失败与模型语义错误分别记录。当前结果与不足见 [实测报告](SINGLE_MEMORY_EVALUATION.md)。

公共记忆的百轮回归使用 `evaluation/public_memory_120.jsonl`。`scripts/evaluate_public_memory_120.py` 用于模型语义对照；`scripts/evaluate_public_memory_e2e_120.py` 启动正式 daemon，经真实 `/v1/messages`、maintenance queue、准入和 SQLite 提交后读取最终状态，是公共记忆模块的正式验收轨道。覆盖六类新增、更新、删除、无效输入和跨类别混合。运行方法、回放方式、逐条结果和当前结果见 [公共记忆120轮评测](evaluation/PUBLIC_MEMORY_120.md)。

私有记忆 extract 与 Dream 的百轮回归使用 `evaluation/private_memory_120.jsonl` 和 `evaluation/dream_120.jsonl`。`tests/private_dream_policy_120.rs` 验证 `PrivatePolicy::no_information`、`PrivatePolicy::admits` 和 fixture 结构；`scripts/evaluate_private_dream_e2e_120.py` 分别运行正式消息写入链路和正式 Dream job，检查最终 memory、trigger、validity、dead queue 与 JSON 恢复。运行方法、覆盖和当前结果见 [私有记忆与Dream 120轮评测](evaluation/PRIVATE_DREAM_120.md)。

私有记忆召回使用 `evaluation/private_recall_policy_120.jsonl` 验证 `PrivatePolicy::skip_recall`，并用 `evaluation/private_recall_quality_60.jsonl` 覆盖词面、触发词、上下文、时间锚点和无答案场景。`scripts/evaluate_private_recall_60.py` 支持默认2秒预算和长预算诊断，分别报告质量、降级、过期泄漏与模型真实效率，见 [私有记忆召回评测](evaluation/PRIVATE_RECALL_60.md)。

## 评判原则

- extract：正例覆盖身份、关系、持续安排、限制、更新、删除、长文；负例覆盖问候、即时操作、情绪、假设、一般知识和凭据。
- Dream：冲突清理、重复合并、互补约束、否定保留、不同人物/历史事件并存；另以确定性测试检查最高score源的整组统计继承。
- recall：需要召回和无需召回分组统计；列出Precision/Recall对应的样本定义，避免把所有空回答算正确。
- 报告包含p50/p95/max、模型正常与fallback，保持输入和首轮报告。语义检查基于固定关键词与数量，额外人工核对翻译、同义词和约束；不声称通用准确率或公开基准排名。
- 修改必须改善通用规则，不以单个测试名称、实体名或数字增加分支。新能力应增加未参与优化的留出场景。

旧三层公开基准结果是版本1历史观察，不能充当单层版本得分。本次没有重新跑完整LongMemEval或LoCoMo。

连续消息写入→extract→独立Dream→跨thread更新/遗忘→召回的真实链路单独运行，使用独立报告路径：

```sh
SESSION_V2_MODEL_READY=/tmp/session-v2-model.json \
SESSION_V2_REPORT=reports/single-memory-v2/sequential.json \
cargo test --test single_memory_live nas_sequential_end_to_end -- --ignored --nocapture --test-threads=1
```

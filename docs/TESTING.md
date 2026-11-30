# 评测体系与可复现实验

## 1. 分层证据

本服务保留完整回归与语义fixture，不以少量漂亮案例替代质量验收。程序回归、真实模型单阶段、完整服务API、自然持续写入是不同证据，不能相互代替。当前可靠性结果见 [RELIABILITY_VALIDATION.md](RELIABILITY_VALIDATION.md)，schema8历史基线见 [BENCHMARK_REPORT.md](BENCHMARK_REPORT.md)。

| 层级 | 测什么 | 不能推出什么 |
|---|---|---|
| Rust/Python离线合同 | 隔离、事务、计数、容量、时间、降级、队列恢复 | 真实Qwen语义准确率 |
| 直接模型fixture | 提取、合并、摘要、相关性输出质量 | 完整接口时延和状态一致性 |
| 合成SQL预置＋真实API | 满2KB召回、跨天检索、冷热升级 | 自然extract持续写入质量 |
| 自然消息连续写入 | 由消息产生三层记忆的质量、冲突和遗忘 | 任意开放域长期稳定性 |
| 多轮笔记压缩 | 语义保留、否定/状态、体积与次数 | 无损记忆或无限轮次可靠性 |

全部现场数据为合成内容；客户端顺序执行，最多4并发约束。不要同时启动以下多个评测命令，也不要把脚本指向生产数据库。输出默认放被忽略的reports/或系统临时目录，不提交原始日志和SQLite。

## 2. 离线合同覆盖

以下命令均在独立 agent-session-service 项目根目录（含 Cargo.toml）执行。

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo test --locked --all-features -- --test-threads=4
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo fmt --all -- --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo build --release --locked
```

| 关键合同 | 源码入口 |
|---|---|
| UDS peer UID/header/agent隔离、API错误 | [api_uds.rs](../tests/api_uds.rs) |
| tool完整轮次、搜索轮次/字节、模型失败 | [context_turns.rs](../tests/context_turns.rs)、[recall_contract.rs](../tests/recall_contract.rs) |
| 日期、时区、日历边界 | [dates.rs](../src/dates.rs)中的单元测试 |
| FIFO、user打标、final兜底、重试/删除屏障 | [store_lifecycle.rs](../tests/store_lifecycle.rs)、[lifecycle_contract.rs](../tests/lifecycle_contract.rs) |
| 独立精炼与先压缩后追加、UTF-8安全上限 | [message_note_flows.rs](../tests/message_note_flows.rs) |
| 公私路由、同阶段更新与证据、画像 | [private_extract_revision.rs](../tests/private_extract_revision.rs)、[shared_contract.rs](../tests/shared_contract.rs) |
| 全局score、容量淘汰、2KB与迁移统计 | [memory_redesign_v2.rs](../tests/memory_redesign_v2.rs)、[memory_scale.rs](../tests/memory_scale.rs) |
| Dream游标分页、高水位、提交/重试、隐私 | [dream_cursor.rs](../tests/dream_cursor.rs)、[dream_privacy.rs](../tests/dream_privacy.rs) |
| 合并独立事实与冲突审核 | [dream_merging.rs](../tests/dream_merging.rs)、[regression_review.rs](../tests/regression_review.rs) |
| JSON恢复、格式纠正与共享deadline | [model_transport.rs](../tests/model_transport.rs) |

## 3. 前台召回的真实模型评测

先按 [RUNBOOK.md](RUNBOOK.md) 启动模型代理。在运行评测的新终端中，进入独立服务根目录并设置同样的目录变量；若启动代理时自定义了SESSION_RUNTIME，这里使用相同值：

```sh
export CARGO_TARGET_DIR="$PWD/target"
export SESSION_RUNTIME="${TMPDIR:-/tmp}/session-dev-$(id -u)"
```

下列命令读取该运行目录下的model.json。每条命令独立启动本机临时服务，结束后关闭；已编译二进制不反复构建。

```sh
python3 scripts/evaluate_context.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --repeats 2 --output reports/context.json

python3 scripts/evaluate_calendar_poc.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --output reports/calendar.json

python3 scripts/evaluate_recall_matrix.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --repeats 3 --between-requests-ms 250 --output reports/recall.json
```

- [context_api.jsonl](../evaluation/context_api.jsonl)：今天/昨天、实体属性、摄像头历史与即时操作、无命中、问候、一般知识、两语言、完整轮次和限额；22条每次。
- [context_calendar_poc.jsonl](../evaluation/context_calendar_poc.jsonl)：上周/上周五/上月5号与邻日干扰，轮次和字节上限，跨owner/thread隔离；8条。按运行当天Asia/Shanghai计算种子时间，跨午夜运行会报错，避免基准日期悄然变更。
- [recall_capacity_matrix.jsonl](../evaluation/recall_capacity_matrix.jsonl)：词面、改述、指代、多主题、无需召回和未知事实；active精确2048bytes。额外2条冷记忆恢复和10条直接模型诊断分别记账。

容量fixture恰有40个短条目，并非服务候选上限；全部active发送给模型，另加BM25冷层top5。脚本“完整40候选直接模型”仅诊断生成速度，取消前台deadline，不是生产召回配置。

## 4. 公共记忆与私有三层维护

```sh
python3 scripts/evaluate_public.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --output reports/public.json

python3 scripts/evaluate_dream.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --output reports/dream.json

python3 scripts/evaluate_memory_scale.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --output reports/memory-scale.json
```

自然规模集 [memory_scale.jsonl](../evaluation/memory_scale.jsonl) 包含175步。首轮不要用continue-after-dead；dead、自动补偿和人工待办均须单独统计。为定位后续问题而启用恢复/取消时，必须单列人工干预和取消数，不能把部分完成或恢复跑计为完整自然通过。

| 目标 | 必须记录的评价维度 |
|---|---|
| profile | 稳定字段准确率；active画像抽离；变更/删除后旧身份残留；独立字段丢失；≤5条 |
| active | 简洁度/证据支持；临时信息误写；矛盾更新；兼容事实合并保留；始终≤2048bytes |
| outdated | 最近公共原话驱动升级命中；跨层冲突清理；分数淘汰顺序；无压力误删除 |
| 访问统计 | 初始1；真实召回刷新年龄；Dream只加count不刷新年龄；冷热迁移不重置；重试不重复计数 |
| Dream | 合并信息损失；不同主体误判；分页游标不丢失；cursor提交与记忆原子；没有新公共对话不伪造相关性 |
| 私有召回 | exact、precision、recall、负例误召回、degraded率、p50/p95/max、冷项恢复 |
| 公共记忆 | 六类别精确JSON；明确持久意图；同类冲突替换；跨owner/home零泄露；master唯一写者 |

fixture的expected由语义要求定义，不能用本次模型预测反写答案。模型质量改进必须在跨领域保留集验证；不要把具体失败句或特殊词硬塞提示词来过单例。

## 5. 日常笔记质量

```sh
python3 scripts/evaluate_notes.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --output reports/notes.json

python3 scripts/evaluate_quality.py \
  --model-ready "$SESSION_RUNTIME/model.json" \
  --binary "$CARGO_TARGET_DIR/release/ug-agent-sessiond" \
  --compressions 3 --output reports/quality.json
```

使用 [note_message_flows.json](../evaluation/note_message_flows.json)、[note_fidelity_mixed.json](../evaluation/note_fidelity_mixed.json) 与 [note_fidelity.py](../scripts/note_fidelity.py)。分别评价设备操作/寒暄排除、新实体提炼、单轮200bytes、首次与多次压缩、时间/主体/数字/否定/条件/未完成状态保留。

只检查“存在关键词”不足以证明“尚未完成”仍成立。必须记录每次compression_count、压缩前后字节、保留与遗漏事实。未达到第三次压缩不能声称通过三轮压缩。

## 6. 判定与报告

隔离/容量/事务安全合同失败必须失败；真实语义用例逐条保留差异。HTTP200、无dead、延迟<2s、返回正确是四个不同条件。召回脚本将降级也视为未满足完整模型路径验收，即使回退碰巧选对；报告应解释非零退出原因。

复现实验应至少重复3次，并加入维护与前台竞争的≤4并发测试后再定义生产SLO。本次文档交付只执行报告明确列出的集合，未重跑的长周期套件不能沿用历史结论冒充本次通过。

## 7. 风险改进回归与真实画像评测

[partition_maintenance.rs](../tests/partition_maintenance.rs) 覆盖分区公平、同分区互斥、dead补偿/通知/人工维护、旧任务保护和线程删除保留记忆；[profile_semantics.rs](../tests/profile_semantics.rs) 使用明确脚本化模型响应测试来源、稳定性审核拒绝、容量、抽离、变更和连续100次更新。后者是程序合同验证，不代表真实模型质量。

真实端侧画像测试使用固定合成集 [profile_stability.jsonl](../evaluation/profile_stability.jsonl)，包含初始10项和新增10项扩展回归样本（曾参与诊断，不作为独立盲测），涵盖职业、出身、稳定与不确定爱好、临时地址、身份撤回、短期例外及满5条画像，以及英语/德语、第三人信息与复合事实。命令在 独立服务根目录运行：

```sh
mkdir -p reports
SESSION_PROFILE_MODEL_READY="$SESSION_RUNTIME/model.json" SESSION_PROFILE_REPORT="$PWD/reports/profile-stability.json" cargo test --locked --test profile_live -- --ignored --nocapture --test-threads=1
```

这是预置 active/profile 后调用生产画像阶段的真实模型测试，顺序执行；不能当作完整自然提取、全量Dream或召回SLA评测。失败记录保留，禁止反写Gold或在prompt中加入测试专用分支。最新实际执行情况见 [RELIABILITY_VALIDATION.md](RELIABILITY_VALIDATION.md)。

## 8. 历史评测与详细质量方案

早期阶段评测和失败分析保留在 [TESTING_HISTORY.md](TESTING_HISTORY.md)，不能作为当前代码已通过全量语义验收的证据。百条连续写入判分见 [MEMORY_EVALUATION.md](MEMORY_EVALUATION.md)，整体质量目标见 [QUALITY_PLAN.md](QUALITY_PLAN.md)，评测集口径见 [evaluation/README.md](evaluation/README.md)。当前启动命令以 [RUNBOOK.md](RUNBOOK.md) 为准。

## 9. 公开基准测试计划

LongMemEval、LoCoMo、MemoryAgentBench及Mem0同条件对照的范围、适配、评分和瓶颈诊断见 [PUBLIC_BENCHMARK_PLAN.md](PUBLIC_BENCHMARK_PLAN.md)。LongMemEval_S / LoCoMo 已有环境和运行驱动，操作见 [PUBLIC_BENCHMARK_RUNBOOK.md](PUBLIC_BENCHMARK_RUNBOOK.md)；实际覆盖及分数以忽略目录 `reports/public-bench/` 的报告为准，不将接入完成等同于全量测试完成。

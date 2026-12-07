# 记忆服务质量用例

下文命令和数据路径均相对于 独立服务根目录（含 Cargo.toml 的目录），不是本说明所在目录。

`model_cases.jsonl` 是独立于模型输出编写的合成验收输入与预期，包括六类公共记忆、负例、冲突、删除、私有事实、摘要、检索和三层整理。任何预期修改都须解释产品语义，不能用当前预测反写预期。

`scripts/evaluate_live.py --model-only` 通过临时本地 UDS 代理调用 NAS 实际 Qwen，验证提示词质量与实际耗时。完整模式自行启动独立本地服务和临时 SQLite，经过 HTTP API 写入、后台维护和召回，验证隔离、跨线程复用、近两轮、冲突和明确降级。不会向 NAS 上的会话或记忆服务写数据。

报告写入忽略的 `reports/`。报告区分协议/质量与延迟，给出总样本数、失败案例和 p50/p95，以及 2 秒目标命中率。超时后的降级结果不算真实模型成功。短样本结果不是生产SLA。

`scripts/evaluate_live.py --skip-model-cases --focus lifecycle --model-ready <ready.json>` 单独复测六条私有事实、独立分层、兼容事实共存和明确遗忘。此子集沿用完整测试的事实与预期，报告需与完整测试分别保留。

`scripts/evaluate_capacity.py --model-ready <ready.json>` 在独立临时 SQLite 直接填入 40 条合成事实（精确 2 KiB），记录默认2000ms私有召回预算下的 API 耗时、降级与正确证据，以及同候选的原始模型实际耗时。长预算诊断可显式调大`recall.timeout_ms`；它只评估召回容量，不代表记忆提取或分层维护的满容量质量。此诊断应单独运行，避免与其它真实模型评测争用 NAS。

`forget_cases.jsonl` 单独覆盖统一私有 extract 的明确遗忘和无匹配空集，可通过 `--model-only --fixtures evaluation/forget_cases.jsonl` 运行。API路径仍经过程序的身份、证据、候选、事实审核与删除谱系校验。

- `private_quality.jsonl`：本轮私有三层记忆端到端写入、画像更新/删除和噪声准入合同。
- `private_recall_quality.jsonl`：40条2KiB私有记忆中的相关、无关和缺失事实召回合同。期望ID与 `evaluate_capacity.fixture()` 的稳定清单对应。
- `scripts/evaluate_quality.py`：连续同日压缩与冷热召回状态验证；质量分数与模型降级独立报告。

## 三层大量写入与满窗查询矩阵

- `memory_scale.jsonl`：175轮固定顺序输入，128条多属性持续任务事实及画像、冲突、噪声、删除边界；采用真实message写入，不预填记忆。
- `recall_capacity_matrix.jsonl`：12类具体查询，覆盖同词、多目标、语义改述、上下文指代、缺失事实、规则负例；40条候选正文精确2048字节的独立召回轨道。
- 两者均为预先设定语义期望的合成回归输入，失败应保留；并非生产用户分布的统计样本。本服务的完整运行说明见 [TESTING.md](../TESTING.md)。

本次模型任务迁移：note_selection_correction更名note_refinement_correction，仍要求否定/主体/时间完整；dream_stable_vs_temporary拆分为context_current_vs_unrelated及程序层字段/容量测试。private_forget使用统一 extract_private_memory 的 delete 操作，候选与被删除事实保持不变。协议修改来自显式需求，不改变语义Gold。

2026-11-26消息流程变更：note_refine改为当前轮messages→has_value/refined_dialogue（200字节），note_compress改为纯文本。更正用例的主体/时间/否定预期保持，删除旧候选ID协议预期。新增note_message_flows.json通过100条简短轮次自然累积到多次压缩，evaluate_notes按追加前4096阈值及4297硬上限判断；旧note_compression.json保留为历史长输入资料，不作为新默认。schema_v5.sql是冻结迁移输入，避免从新schema反向构造导致重复加列。各版本的执行状态以对应 reports 目录的 manifest 和报告为准。

## 精炼提取评测迁移

`private_revision.jsonl` 是本次新增的12轮固定集，覆盖现有画像读取、身份变化、遗忘、约束保留、语义重复、长消息精炼、否定与条件。提示词示例不引用这些实体或全文。

大规模写入的 `source_fidelity` 原指标要求正文逐字来自原话，与精炼写入新合同冲突，现更名 `evidence_provenance`：检验证据能追溯到输入或已验证来源。它不证明摘要语义正确；原有 required/absent 事实组继续独立判分，不能删除或改宽来追求通过。未受压力的旧事实保护允许有溯源的精炼合并，不允许无来源丢失。历史结果不可与新指标直接等价比较。

新专项的 `occupation_change` 初版用“护士”作为禁词，会把“研究员，不再做护士”误判为冲突。修正后禁止的是旧职业的肯定陈述“我是一名护士 / 我现在是护士”，仍要求新职业“研究员”；原失败报告保留。这是正负命题区分，不是放宽允许同时从事互斥职业的行为。`conditional_information` 的缺失则是生产缺陷：假设词过滤误伤否定假设的约束，已先用准入层正反例复现，之后修改通用否定范围规则，未加入场景专属提示词。


## 历史事实正文保留审核

`scripts/audit_memory_retention.py <scale.json> --output <retention.json>` 重放既有快照，不再请求模型。它跟踪 scale 中被标记为独立 durable 的固定事实组，只检查未被替代记忆的正文，不用 evidence 代替内容检查；同一事实组不能分散在无关条目里拼凑满足。无容量压力的消失与压力下的移除分开报告，后者不直接称为正确淘汰，评分顺序另由确定性测试验证。

该审核是严格字面探针：同义改述或公共前后缀合写也可能导致未命中，报告须抽查并区分词面差异与真实遗漏，不能把它直接称为人工语义准确率。适用夹具中的独立 durable 事实不在后续被更正或要求遗忘；标准 scale 的最后一次更正/遗忘针对另一个独立行程。


## 后台推理模式诊断

`maintenance_mode_probe.jsonl` 与 `evaluate_reasoning_modes.py` 使用相同提示词、输入和2048-token输出预算，串行比较请求关闭/开启推理。记录真实输出、耗时、截断及是否观察到独立reasoning字段；“请求开启”不能直接等同“服务已启用”。固定事实词组只作保真探针，结果需逐项阅读，不能替代API端到端或175轮维护验收。该诊断不自动修改生产模式、提示词、预算或deadline。


## 召回指标中丢失正例的归属

自然流正例如果在维护阶段已经丢失，对应 expected ID 会为空；此时仍计为维护/端到端失败，
不能把它改算成语义负例。`fact_present=false` 的行从 negative_false_positive_rate 分母中排除，
其他准确率、精确集合和失败计数照常保留。上下文指代探针也必须标记目标事实是否仍存在。
历史原报告不覆盖；重算聚合指标另存源报告及 scorer 哈希，不改响应、Gold 或逐例判定。

完整自然写入的质量判定另见 [MEMORY_EVALUATION.md](../MEMORY_EVALUATION.md)。

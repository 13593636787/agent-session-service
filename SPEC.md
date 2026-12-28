# agent-session-service 单层记忆功能规格

当前合同为单层 memory / 多语言融合架构（中/英/德/意/法/西 6 语）。接口统一使用 `/v1/` 路由；私有状态结构仅维护单层 `memory`，不再保留旧版 `profile/active/outdated`。

## 1. 身份与存储

- UDS peer UID、固定 `agent_id`、可信用户与 home 身份构成访问边界。
- 上下文按 `owner/home/thread` 隔离，私有上下文额外按 `agent` 隔离。
- 公共记忆按 `owner/home` 隔离；私有 memory 按 `owner/home/agent` 隔离，跨 thread 复用。
- 删除 thread 不删除任何持久记忆。清空记忆使旧提取和 Dream 失效，不能通过旧任务恢复。

## 2. 写入与上下文

- `role` 接受 `user`、`assistant`、`tool`；严格以 `turn_id`（非空、≤ 128 字节、无空白与控制字符，已移除 `final_message`）管理轮次边界，`ordinal` 可省略并由服务端单调分配。
- 记忆提取仅针对 `user` 消息触发（`tool` 与 `assistant` 不触发记忆抽取）；`public_writer` 写入 `assistant` 时异步入队该完整轮次的公共笔记精炼。
- 原话落盘、FTS5 词干索引与 `jobs` 入队在同一事务完成（`SAVEPOINT` 保护队列超额仅跳过入队或分区内淘汰，不回滚对话落盘）；仅真实记忆处理完成后标记 `user` 消息 `memory_extracted`。
- 公共笔记先按需压缩旧笔记，再精炼当前轮，精炼追加上限 200 字节；现有笔记达到 4096 字节触发压缩。
- `private/recent` 默认两完整轮，支持 `turn_count`；`private/search` 支持 6 语自然日期解析（默认按 NAS 本地时区）与支持多轮隐式指代补全的 `fts5_bm25_fallback` 降级，返回完整轮消息，默认 10 轮 / 4096 content 字节。

## 3. 公共记忆

仅配置为 `public_writer=true` 的 Agent（标准架构下为 `master-agent`）维护面向设备/助手执行的六类偏好：设备别名、澄清默认、媒体偏好、音量、语言、回复偏好。严格区分“个人喜好”与“设备执行偏好”，按 `eligible_shared_upserts` + 多语言 BM25 按需送入存量参考项，配合 `device_aliases` 两层方向兜底与 `media_preferences` 按 `create_time` 极性消歧；公共召回不调用 LLM。

## 4. 私有 extract

- 唯一类型 `kind=memory`，每分区最多 200 条；程序准入硬上限 <= 512 UTF-8 字节（旧迁移文本原样保留），并在 `extract_private` 的 `limits.memory_text_bytes` 与 V2 提示词中软引导单条 <= 200 UTF-8 字节（超 200B 且 ≤ 512B 不截断、不拒收）。
- 提取前自动过滤过期记忆；活跃条目 `> 40` 时按三路独立上限筛选送入模型：**6 语 BM25F Top 30 + 最近更新（Recent）Top 5 + 平滑衰减 Score Top 5（合计 ≤ 40 条）**，未选条目在提交阶段完整保留。
- extract 同时提炼、新增、更新、删除（`update` + 空 `text` 自动归一为 `delete`，无 `target_ids` 的非空 `update` 自动转为 `insert`）；带 `validity_date` 的一次性事件不会覆盖永久记忆。
- 每条有效 memory 可带最多 8 个、总计最多 512 字节的 `recall_triggers`；程序负责去重、剔除正文已有词、过滤控制字符并截断，不维护泛词黑名单。
- 成功路径一次 extract 模型调用；没有独立 conflict/verify/profile 角色。用户显式新增/更新同步刷新 `usage.last_confirmed_at_ms`。
- 程序验证 ID、容量、凭据、否定遗忘保护与原子性；格式/局部校验失败走三层容错后处理与精准结构化升温重试（上限 3 次，耗尽安全跳过，不维护死信队列）。

## 5. autoDream

- 双重门控：仅当 `dream_enabled=true`、距上次 Dream `>= 24h`（首次除外）且自上次 Dream 后变更 `>= 5` 条时才入队独立任务。与 extract 同分区互斥；提取优先，待执行 Dream 合并。
- 背景为游标后公共与本 agent 私有对话（分页 64 条 / 32 KiB），先经前置过滤仅保留有效 `user` 原话（剔除 `assistant`、寒暄、纯控家与凭据）。
- 过滤过期记忆后，按 **变更种子（≤ 10 条）+ BM25F 补齐至 ≤ 25 条 + 确定性冷记忆轮巡 Top 5（缺触发词优先，其次最久未审 `last_reviewed_at_ms`），总计 ≤ 30 条且累计估算 ≤ 1500 tokens（先到为准）** 送入模型，对话按 `550 tokens` 预算截取，输出 `triggers`、`merges`、`deletes`；发生子集筛选的末页提交时回写送审条目的 `last_reviewed_at_ms`（不修改 `access_count`/`last_accessed_at_ms`）。所有模型调用统一受 `[model].max_context_tokens`（默认 `4096`）总上下限约束，并支持 HTTP 500/400 Token 超限自动裁剪重试（至多 2 轮）。
- 任一源为永久记忆则合并结果保持永久 `""`；多次合并拼接 `evidence` 按 UTF-8 上限截断；终次重试允许安全局部抢救（Salvage）合法项；游标重置前执行快照变更校验，防止跳过并发新增的积压对话。
- 合并复制最高 score 源条目的整组访问次数和时间；无访问递增或年龄归零。Dream 失败不推进游标、不重置门，也不回滚之前 extract。

## 6. 统计与容量

平滑衰减公式移除 60 天硬冻结地板：`CAP = 2.0`、`SCALE = 6.0`、`HALF_LIFE = 45d`、`BASELINE = 0.10`，最近活跃时间取 `created_at_ms`/`updated_at_ms`/`last_accessed_at_ms`/`last_recalled_at_ms`/`last_confirmed_at_ms` 最大值，并提供固定尺度归一化热度 $U_i \in [0, 1]$。新条目 `access_count = 1`；仅正常模型路径命中召回才递增 `access_count` 并刷新访问时间，**降级召回仅递增审计 `recall_count`**；修改、合并与 Dream 轮巡不虚增热度。超 200 条按 4 层 `compare_for_retention` 淘汰：过期/非法日期最先淘汰 → 受保护持久安全/过敏/医疗/重要日程事实 → 7 天新写入/刚确认冷静期 → 其余普通条目按平滑 `score` 及确定性次序淘汰。

## 7. 召回

6 语 fielded BM25F 将 `text` 与 `recall_triggers` 作为两个独立长度归一化字段（等效词频权重 `text = 0.75`、`recall_triggers = 0.45`，二者非概率分配无需和为 1，锁死正文 `0.75` 保证正文精确命中压倒触发词且不漂移下游阈值；词频饱和系数 `k1 = 1.2`；长度惩罚 `b_text = 0.75` 强抑制长正文、`b_triggers = 0.25` 轻惩罚富触发词），并在私有记忆召回入口执行 6 语口语追问虚词清洗。私有召回先读最近 3 轮私有对话，再执行三路粗召：**当前 Query BM25F Top 12 + 近 1–2 轮用户上下文 BM25F Top 4 + 独立封顶平滑 `score` Top 3**（大库 `> 19` 严格封顶防 0 命中热噪灌入，小库 `<= 19` 保留全量排序）；送交 LLM 挑选 0–5 条。

模型默认超时 `4000ms`（可配置 `[recall].private_memory_timeout_ms`，支持单次请求 `timeout_ms` 覆盖，`<= 0` 直接跳过模型走降级）。超时、熔断器打开（连续 3 次超时/不可用触发，初始冷却 20s 指数退避，10ms 内快速降级）、模型失败或并发 revision 变更时，回退至有界乘法弱加成 $H_i = B_{\text{eff}}(i) \cdot (1 + 0.12 \cdot U_i)$ + 尺度无关 $\text{IDF}_{\max}(N)$ 条件上下文分支（**A 分支底线 `norm_cur >= 0.18`** 卡在全库高频泛词 `< 0.15` 与有效单触发词 `> 0.25` 之间判定当前句有效命中，未触发弱单 bigram 上文覆写时 Top 3；**B 分支上文底线 `norm_ctx >= 0.22`** 较 A 分支更严以抑制多轮口语上文弱碰瓷，仅在隐式指代场景启用并限 Top 2；无代词独立未命中直接返回空，话题切换零泄漏），之后统一执行冲突消歧 `disambiguate`，并在 Langfuse 完整记录 6 语虚词命中、BM25F 参数与全部边界判定参数。响应必须暴露降级状态、原因与统计写回状态。

## 8. 验收

默认离线测试不得访问模型，覆盖身份隔离、单事务写入、6 语分词词干、JSON/语义自愈、4 层容量淘汰、三路候选、乘法降级、隐式指代上下文补全、降级热度隔离与熔断器。真实端侧 `Qwen3.5-4B` 与可选 Langfuse 全链路评测通过 `scripts/langfuse_eval.py` 批量运行并执行零退化门禁。

详细架构见 [DESIGN.md](DESIGN.md)，接口契约见 [AGENT_SESSION_SERVICE_API.md](AGENT_SESSION_SERVICE_API.md)，全模块实测报告见 [AGENT_SESSION_SERVICE_TEST.md](AGENT_SESSION_SERVICE_TEST.md)。

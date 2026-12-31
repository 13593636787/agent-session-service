# agent-session-service 单层记忆功能规格（Schema v21）

当前合同为单层 `private_memories`（默认单用户分区上限 `200` 条对话记忆 + 6 级零模型确定性保留过滤，显式 `.md` KV 豁免且支持 `max_private_memories = 0` 万级无上限 FTS5 索引模式）+ 6 类结构化 `shared_memories` 多语言融合架构（中/英/德/意/法/西 6 语）。接口统一使用 `/v1/` 路由；完整对齐 A36/A37 融合方案标准 `OpenID + threadId` 统一会话、语音设备会话长期记忆只读门控与删会话四层单点级联清理。

## 1. 身份与存储

- UDS peer UID、固定 `agent_id`、三档主体安全头（`verified` / `unverified_voice` / `device_public`）与 home 身份构成硬访问边界。
- 上下文按 `owner/home/thread` 隔离，私有上下文额外按 `agent` 隔离。
- 公共记忆按家庭级（`device_aliases`、`clarification_defaults`）与用户级（其余 4 类）双作用域隔离；私有记忆按 `owner/home/agent` 隔离，跨 thread 复用。
- **语音设备会话长期记忆只读门控**：当请求携带 `x-session-source: voice|audio|speaker` 或目标线程 `thread_type IN ('voice','audio')` 时，正常记录多轮上下文与脱敏 `public_refs` 接力句柄并开放公共/私有长期记忆只读召回，但强制关闭该会话的自动长期记忆提取（`manage_memory = 0` 且不入队 `memory` 任务，`autoDream` 自动跳过）并拒绝显式 `PUT/DELETE /v1/memory/{public,private}`（返回 `403`），防止访客或环境音污染家庭拓扑与宿主长期偏好。
- 删除 thread 单点级联清理该线程下公开消息、认知轮次、滚动摘要、各 Agent 绑定该线程的 `agent_private_entries` 私有轨迹及在途任务（同时写入 `thread_deletions` 增量墓碑），不删除任何持久长期记忆；清空记忆推进作用域屏障使在途旧提取和 Dream 失效，不能通过旧任务复活。

## 2. 写入与上下文

- `POST /v1/messages` 统一且仅采用 `messages` 消息列表写入模式（`1..=64` 条单事务原子落库，单条消息亦传单元素数组；已移除 `message` 单条字段与 `ordinal` 字段）；`role` 接受 `user`、`assistant`、`tool`，严格以 `turn_id`（非空、≤ 128 字节、无空白与控制字符）管理轮次边界，轮次内消息顺序由输入顺序与单调自增 `seq` 唯一决定。
- 记忆提取任务仅由 `user` 消息触发入队（`tool` 与 `assistant` 不单独入队提取任务，但同轮已落库的 `assistant` / 摘要化 `tool` 作为本轮只读事实辅助背景供 `extract_private` 消解指代与固化事实）；`public_writer` 写入 `assistant` 且 `summary_enabled = true` 时异步入队该完整轮次的公共笔记精炼。
- 原话落盘、FTS5 词干索引与 `jobs` 入队在同一事务完成（`SAVEPOINT` 保护队列超额仅在分区内淘汰最旧待跑任务或跳过入队，绝不回滚对话落盘）；仅真实记忆处理完成后标记 `user` 消息 `memory_extracted`。
- 公共笔记先按需压缩旧笔记（默认阈值 `4096` 字节，可配置 `1024..=65536`），再精炼当前轮（追加上限 200 字节）。
- `private/recent` 默认返回最近两完整轮，支持 `turn_count`；`private/search` 支持 6 语自然历史日期（含单日时段/时刻）解析与支持多轮隐式指代补全的两阶段双通道 `fts5_bm25_fallback` 降级，默认 10 轮 / 4096 content 字节。

## 3. 公共记忆

全部 `verified` Agent 在 `POST /v1/messages`（`manage_memory = true`）上统一按 `home_id` 串行执行阶段 1 公共记忆前置过滤与提取（显式 `PUT/DELETE /v1/memory/public` 仍仅限 `public_writer = true`）。严格区分“个人日常喜好”与“家庭设备/助手执行偏好”，按 `eligible_shared_upserts` + 多语言 BM25 按需送入存量参考项，配合 `device_aliases` 两层方向兜底与 `media_preferences` 按 `create_time` 极性消歧；公共召回不调用 LLM。

## 4. 私有 extract（单次高保真提取）

- 唯一类型 `kind = memory`，单分区 `(owner_id, home_id, agent_id)` 默认上限 `[maintenance].max_private_memories = 200` 条非 KV 对话记忆（`0` 表示不限条数）；程序准入硬上限 `<= 512` UTF-8 字节（显式 API `PUT /v1/memory/private` 支持 `<= 16 KiB` 纯文本），并在 `extract_private` 的 `limits.memory_text_bytes` 与 V2 提示词中软引导单条 `<= 320` UTF-8 字节。
- 按 `[model].max_context_tokens` 自适应三档筛选参考候选（`<= 4096` 时 `BM25F Top 10 + Recent Top 2 + Score Top 2 = 14 条`；`<= 8192` 时 `16 + 3 + 3 = 22 条`；更大窗口 `24 + 4 + 4 = 32 条`）；当分区记忆规模庞大时先经 SQLite FTS5 `private_memories_fts` Top-128 索引粗筛避免全表扫描，未选中记忆在提交阶段 100% 完整保留。
- V2 提示词强制要求先填写原文 `evidence` 证据锚点、再落盘 `text` 正文，结合会话时间戳将相对时间固化为绝对日历日期（写入 `event_start_ymd` / `event_end_ymd`，自动剥离 `YYYY-XX-XX` 等伪占位符；`extract_private` 已彻底移除 `validity_date` 抽取逻辑）。
- 支持同轮多原子事实拆分提取（单次最多 16 操作）；`update` + 空 `text` 仅在明确否定/撤销语义下降级为 `delete`，复合记忆局部撤回由 `partial_retraction_guard` 强制拦截误删并引导精准 `update`；显式 KV（`.md`）条目在 `extract_private` 中只读参考、严禁覆写或删除。
- 每条有效 memory 可携带最多 **10 个**（总计 `<= 512` 字节）双维 `recall_triggers`（兼顾同义口语词与零词面场景/上位品类检索锚点）；成功路径仅需 **1 次** `extract_private_memory` 模型调用。

## 5. autoDream

- 双重门控：仅当 `dream_enabled = true`、距上次 Dream `>= 24h`（首次除外）且自上次 Dream 后变更 `>= 5` 条时才入队独立任务；与同分区 extract 互斥且提取优先。
- 背景为游标后 `manage_memory = 1` 的公共与本 Agent 私有有效 `user` 原话（正向 450-token 预算分页，不跳过未审对话）；按 **变更种子（≤ 10）+ BM25F 补齐至 ≤ 25 + 冷记忆轮巡 Top 5（总计 ≤ 30 条且 ≤ 1300 tokens）** 送入模型，输出 `triggers`、`merges`、`deletes`。
- **显式 KV（`.md`）记忆只扩触发词不改正文**：`autoDream` 自动跳过指向显式 KV 条目的 `deletes` 与 `merges`，仅允许为其扩写 `recall_triggers`（保持正文与 `row_revision` 不变）。
- 基础设施临时故障耗尽重试后保游标按 60s 退避重排；终次语义重试支持安全局部抢救（Salvage，严防已删条目复活）。

## 6. 统计与无限容量索引

- 平滑半衰期衰减公式：`CAP = 2.0`、`SCALE = 6.0`、`HALF_LIFE = 45d`、`BASELINE = 0.10`，提供固定尺度归一化热度 $U_i \in [0, 1]$。
- 仅正常有模型路径命中召回递增 `access_count` 并刷新访问时间，**降级召回仅递增审计 `recall_count`**，经内存 `TouchBuffer` 批量异步 CAS 落盘。
- **单用户分区 200 条默认上限与零 LLM 6 级淘汰过滤**：当单分区非 KV 私有记忆超过 `max_private_memories`（默认 `200`，保持在 `<= 256` 全量内存 BM25F 甜点区内）时，在写事务内按确定性 6 级优先级淘汰（显式 KV 永久豁免 → 先清理已过期 `validity_date` → 优先淘汰 Tier 0 超 45 天未复访一次性历史事件与未访问助手套话 → Tier 1 久远未用琐事 → 保护 Tier 2 常态偏好/家庭/设备规格与复访事实 → Tier 3 7 天新近及未来日程 → Tier 4 过敏/忌口/医疗/生日安全事实）；设 `max_private_memories = 0` 时底层依靠 `private_memories_fts` 倒排索引仍可保证万级记忆规模下读写与粗召 `< 5ms`。

## 7. 召回

- 6 语四字段独立长度归一化 Fielded BM25F 综合 `text`（`w = 0.75, b = 0.75`）、`memory_key`（`w = 0.60, b = 0.25`）、`date`（`w = 0.40, b = 0.15`）与 `recall_triggers`（`w = 0.45, b = 0.25`）（`k1 = 1.2`，超长 `.md` 启用截尾均值防稀释，高频主体词施加 $\alpha(\rho)$ 平滑阻尼与 $\text{tf} \le 1$ 饱和封顶），入口统一执行 6 语口语追问虚词清洗及语料验证复合词/亲属词/句中专名昵称扩展。
- 有模型路径先加载最近 3 轮私有对话，执行三路粗召（Query BM25F Top 12 + 近 1–2 轮上下文 BM25F Top 4 + 独立封顶热度 Top 3）送 LLM 选 0–5 条（默认超时 `4000ms`，`timeout_ms <= 0` 直走降级）。
- 降级路径（`< 5ms`）采用有界乘法弱加成 $H_i = B_{\text{eff}}(i) \cdot (1 + 0.12 \cdot U_i)$ 并协同覆盖 6 大纯 BM25F 易损场景：
  - **连续对话隐式指代 A/B 路由**：尺度无关 $\text{IDF}_{\max}(N)$ 归一化下 A 分支底线 `0.18`、B 分支隐式指代上文底线 `0.22`，独立未命中查询直接返回空集零泄漏；
  - **零词面重合召回**：写入期双维 `10` 触发词 + `b_triggers = 0.25` 轻长度惩罚 + 查询期语料验证复合词拆分、亲属同义词与唯一前缀专名昵称同义扩展；
  - **时序推理召回**：写入期 `resolved_dates` 绝对日期固化与异日期情节事件 `update -> insert` 防覆写 + 双端无裸数字复合日期词元合成 + 析取时序/对比双子查询均衡交错选入；
  - **受控残差二跳桥接**：仅当 Top-1 强锚定（`norm_score >= 0.45`）且存在未覆盖显著查询残差 $U_{\text{res}} \neq \emptyset$ 时抽取窄带专名桥接实体，强制要求 `hits_bridge && hits_residual` 双命中（`norm_score >= 0.55`）补充至多 2 条，单跳问题零误触发；
  - **多槽位自适应截断与互补救援**：小库（`bank_size < 16`）保持默认 Top 3 与 `0.45` 紧凑截断；中大型库（`bank_size >= 16` / `>= 40`）或枚举/对比查询自动扩槽至 `10` / `12` 条，启用 `0.24` 多槽位放宽与 `0.22` 未覆盖显著词互补救援；
  - **6 语开放式推荐常态偏好画像补充**：命中开放式推荐/建议意图（排除“上次推荐了什么”历史回查）且主槽位未满时，自动从通过净度过滤的无日期显式禁忌/过敏/偏好画像中按 `(tier, score)` 补齐至多 4 个剩余槽位。

## 8. 统一四层评测与验收标准

默认离线测试（`cargo test --locked -- --test-threads=4`、`module_gate_eval`、`test_prompt_contracts.py`）零模型依赖，覆盖身份隔离、单事务写入、万级 FTS5 扩容、6 语分词词干与日期解析、JSON/语义三层自愈、显式 `.md` KV 保护、A/B 条件上下文路由、多槽位自适应召回与前后台分片熔断器。全链路端到端快速/全量与第三方记忆框架（`mem0`）对比评测统一归口于 [`evaluation/`](evaluation/README.md) 四层目录执行。

详细架构见 [DESIGN.md](DESIGN.md)，接口契约见 [AGENT_SESSION_SERVICE_API.md](AGENT_SESSION_SERVICE_API.md)，实测报告见 [AGENT_SESSION_SERVICE_TEST.md](AGENT_SESSION_SERVICE_TEST.md)。

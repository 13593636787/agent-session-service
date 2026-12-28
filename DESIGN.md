# 会话与记忆全生命周期架构

本设计描述 `agent-session-service` 当前单层 memory 与多语言融合架构（SQLite WAL + FTS5）。私有记忆维护包含 `extract` 与 `autoDream` 两个模型角色，取消旧版三层（profile/active/outdated）及独立 verifier；公共记忆六类规则、滚动笔记摘要、多语言 6 语（中/英/德/意/法/西）检索与全链路高可用保护协同工作。

## 1. 服务与隔离

服务基于 Rust、SQLite WAL（单写连接 + 8 只读连接池）、HTTP/1.1 over Unix Domain Socket 实现，守护进程为 `ug-agent-sessiond`。每个 UDS Socket 强绑定 `agent_id`，内核 `SO_PEERCRED` 校验调用进程 UID 白名单；可信身份头（`x-subject-kind`、`x-speaker-verification`、`x-openid`、`x-home-id`）经 SHA-256 形成 `owner_id/home_id` 边界。JSON 字段不能替代可信身份或越权跨 Agent 读取。

| 数据 | 主作用域 | 跨 thread |
| --- | --- | --- |
| 公共原始对话、日常笔记 | `owner/home/thread` | 否 |
| 私有原始对话与 FTS5 索引 | `owner/home/thread/agent` | 否 |
| 公共六类记忆 | `owner/home/category` | 是 |
| 私有 memory（上限 200 条） | `owner/home/agent/id` | 是 |
| Dream 游标、门计数与记忆 revision | `owner/home/agent` | 是 |

配置中恰好一个 `[[agents]].public_writer = true` 的 Agent（标准架构下为 `master-agent`）负责公共会话线程、可配置滚动日常笔记以及显式 `PUT/DELETE /v1/memory/public`；而在 `POST /v1/messages`（`verified` + `manage_memory = true`）自动维护链路上，**全部 Agent（含 `master-agent`、`ha_agent`、`uclaw` 及后续扩展 Agent）统一执行「公共优先 → 私有回退」维护**，同时每个 Agent 均拥有各自隔离的私有记忆分区与 `autoDream`。删除 thread 仅清理该 thread 的对话、摘要与待执行任务，不删除跨线程沉淀的长期记忆。

## 2. 整体结构

```mermaid
flowchart TB
    Client[可信 Agent / HTTP over UDS] --> API[身份校验 + lang解析 + turn_id合同]
    API --> DB[(SQLite WAL: 原话 + FTS5词干索引)]
    DB -->|同事务 SAVEPOINT 入队 / 超额分区淘汰| Queue[持久分区队列: memory按home_id串行 / summary与dream按owner+home+agent]
    Queue --> Worker[有界 Worker 池]
    Worker --> Public[阶段1 公共记忆前置过滤+提取（全Agent统一先跑 / eligible+BM25按需现有项）]
    Public --> PubHit{命中公共变更?}
    PubHit -->|是| PC[类别/凭据/6语别名方向兜底/极性时间戳消歧 / CAS]
    PC --> Shared[(结构化公共记忆，本轮结束)]
    PubHit -->|否（拦截/空忘/空输出）| PrivPre[阶段2 私有前置过滤 + 未过期BM25F Top30+近期Top5+score Top5 ≤40条]
    PrivPre --> Admission[ID/长度/凭据校验 + 空更新转删除]
    Admission --> Commit[独立事务提交 / 仅user消息标记]
    Commit --> Memory[(private_memories: 全Agent各自独立，每分区≤200条)]
    Commit -->|距离上次Dream≥24h 且 changes≥5| DreamQueue[合并待处理 Dream 任务]
    DB -->|游标后前置过滤的user原话≤450tok + 变更记忆| Dream[autoDream: 变更≤10+BM25F≤25+冷记忆轮巡Top5 ≤30条且≤1300tok]
    DreamQueue --> Dream
    Memory --> Dream
    Dream --> DC[源ID/时序/永久有效期保护/证据截断 / CAS]
    DC --> Memory
    DC --> Cursor[游标快照变更校验后原子推进]
    DB -->|public_writer 完整轮 assistant 且 summary_enabled=true| Notes[异步笔记: ≥summary_max_bytes先压缩 / 再精炼追加]
    Memory --> Candidates[3路候选: BM25F Top12 + 近1-2轮上下文Top4 + score Top3]
    Candidates --> CB{LLM 熔断器}
    CB -->|闭合/半开| Select[LLM select_memory ≤4s]
    CB -->|打开<10ms / 超时 / 异常| Fallback["乘法弱加成 B_eff*(1+0.12*U) + 条件上下文兜底"]
    Select -->|失败或超时| Fallback
    Select --> Touch[异步批量 TouchBuffer（降级仅记审计recall_count）]
    Fallback --> Touch
    Touch --> Client
    Shared -->|确定性类别归并 + 三档白名单投影| Client
```

## 3. 多语言架构（6 语支持与分词/词干流水线）

服务原生支持 6 种语言：**简体中文（`zh-Hans`）、英语（`en`）、德语（`de`）、意大利语（`it`）、法语（`fr`）、西班牙语（`es`）**，并兼容常见 BCP-47 变体自动归一化。

### 3.1 `lang` 参数与三层语言解析
- 所有写入、上下文与记忆检索接口统一接受可选 `lang` 参数（非法码返回 `400 invalid_lang`；`/v1/messages` 若顶层 `lang` 与 `message.lang` 冲突亦返回 `400 invalid_lang`）。
- 统一解析入口 `resolve_api_lang(explicit, text)` 按以下顺序确定工作语言：
  1. 调用方显式传入的合法 `lang`；
  2. 轻量文本语言探针 `detect_text_lang(text)`：CJK 字符直判 `zh-Hans`，拉丁语族综合独有变音符号、语境感知共享重音（区分法语 `-ché` 与意语闭集连词）、法/意省略符前缀剥离（`l'`/`d'`/`dell'` 等）、独占与共享高频虚词矩阵以及词缀形态学打分，平分或证据不足保守返回 `None`；
  3. 探针返回 `None`（如纯编号/数字/中性短串）时统一降级为 `en`。

### 3.2 分词、词干化与策略/提示词配置
- **中文（`zh-Hans`）**：CJK 字符双字切分（bigram）+ 连续拉丁/数字词元，用于 FTS5 索引与 BM25F。
- **拉丁 5 语（`en`/`de`/`it`/`fr`/`es`）**：统一 **5 步流水线**（NFKC 规范化、小写、德语 `ß`→`ss` 与变音折叠 → 非字母数字切分 → 按语种停用词过滤 → 纯 Rust 零 C 依赖 `rust-stemmers` Snowball 词干化 → 去重词干集合），写入 FTS5 与检索侧严格同管线执行。
- **策略词表与日期语法**：前置过滤规则按语种拆分配置在 `config/policies/{zh,en,de,it,fr,es}.toml`；过去日期区间解析与未来 `validity_date` 泛词解析按语种模块化实现于 `src/dates/{zh,en,de,it,fr,es}.rs`，并统一以 NAS 本地时区（`[recall].timezone`）计算日期边界。针对**具体某一天（`start == end`）**的日期泛词，6 语统一兼容后接日内时段（如 `上午/下午/中午/凌晨/傍晚/大清早/正午/午后/黄昏/深夜` 及拉丁 5 语对应时段）、具体时刻（含中文数字、全/半角冒号 `:`/`：`、`点`/`时`、`半/整/钟/一刻/三刻/差X分/多/左右/前后/许`、`am/pm`/`Uhr`/`alle`/`h`/`a las`，并自动隔离相邻星期与时刻数字如 `上周五八点三刻`/`下周四五点`/`下周二十点`）以及日内时间范围/并列（如 `上周三上午9点到11点半`、`上周三上午和下午`），同时内置防误伤守卫（保护 `一点都不`/`下午茶`/`2点500块`/`三点建议`/`几点` 等非时刻表达）。
- **系统提示词版本与语言路由**：
  - `[model].prompt_version` 支持 `"v2"`（默认，启用通用多语言提示词 `prompts/v2/*.md` 与 `prompts/v2/en/*.md`）与 `"v1"`（原提示词 `prompts/*.md` 与 `prompts/en/*.md` 完整封存不动，供灰度/对照回退）；
  - `[model].prompt_language` 支持 `"auto"`（推荐：`zh-Hans` 走中文提示词，其余 5 语走英文提示词）、`"zh"`（全语种统一走中文提示词）与 `"en"`（全语种统一走英文提示词）。

## 4. 上下文写入、轮次合同与单事务入队

- `POST /v1/messages` 严格以 **`turn_id`**（对齐 `ha_agent::TurnId`：非空、≤ 128 字节、无空白及控制字符）管理对话轮次，**已移除旧版 `final_message` 字段**。`ordinal` 可省略，由服务端在同 `turn_id` 内单调递增分配。
- 轮次内首条消息必须为 `role = "user"`；中间可追加 0..N 条 `tool`（仅落 `private_messages`，不入公开视图）；收到 `assistant` 即推进该 `turn_id` 为已完成态（支持同 `turn_id` 续写多条 `assistant`，完整轮次视图自动覆盖截至最新 `assistant` 的全部消息）。
- **记忆提取仅针对 `user` 消息（全 Agent 统一「公共优先 → 私有回退」）**：写入 `user` 原话（`verified` + `manage_memory = true`）即入队 `memory` 任务，`tool` 与 `assistant` 不触发记忆抽取；`Maintenance::process` 严格先执行**阶段 1 公共记忆前置过滤与提取（含空共享库遗忘快路径）**，若产出共享变更则提交并**立即终止**（不进入私有提取与 `autoDream`），若未产出共享变更再执行**阶段 2 私有前置过滤（`private_noise`）、私有记忆提取与 `autoDream` 判定**。调度层 `scheduling::select` 对 `kind = 'memory'` 按 `home_id` 跨所有 Agent 严格串行（彻底消除多 Agent 同家庭写 `device_aliases`/`clarification_defaults` 竞争，不同家庭仍并行执行）。若为 `public_writer` 且 `[maintenance].summary_enabled = true`，写入 `assistant` 时入队该完整 `turn_id` 的 `summary` 笔记精炼任务。
- **单事务写入 + SAVEPOINT 队列保护 + 分区公平淘汰**：原话落盘、FTS5 词干索引与 `jobs` 入队在同一 SQLite 事务内完成（消除双事务漏任务窗口），入队包裹在 `SAVEPOINT` 中；若全局队列满（1024）或单分区超额，仅在超额分区内淘汰最旧 `pending` 任务或跳过本次入队，**绝不回滚原始对话落盘**。

## 5. 公共上下文与可配置滚动笔记维护

公共笔记由 `note_refine` 与 `note_compress` 两个模型角色维护（仅对 `public_writer` 完整轮次触发），并由 `[maintenance]` 两项配置动态控制：

1. **全局开关（`[maintenance].summary_enabled`，默认 `true`）**：设为 `false` 时，服务从入队（`writes.rs`）、调度认领（`scheduling.rs`，即使库内存在历史待跑 `summary` 任务亦绝不认领）、Worker 启动（`main.rs` 跳过拉起 `"summary"` Worker）到执行层（`lifecycle.rs`）全链路关闭，确保 **0 摘要任务、0 摘要模型调用**，且完全不影响公共/私有记忆与 `autoDream`。
2. **动态压缩上限（`[maintenance].summary_max_bytes`，默认 `4096`，校验范围 `1024..=65536`）**：通过 `notes::SummaryBudget::from_max_bytes`（区间钳位与防溢出 `saturating_mul`）按比例派生压缩目标、重试目标与物理存储上限 `storage_bytes = max_bytes + 320 + 1`（默认 `4417` 字节），并在 `POST /v1/context/public` 中如实上报 `summary_compression_threshold_bytes` 与 `summary_max_bytes`。维护前检查已有笔记字节数，达到 `summary_max_bytes` 时先调用 `note_compress` 压缩并由程序按两节重组。
3. `note_refine` 仅处理当前完整轮次，过滤寒暄、控家指令、百科算术等无持续价值内容；超过上限按 UTF-8 边界截断并加 `...` 追加；通过笔记 `revision` CAS 与 `through_seq` 防止重试重复追加。

## 6. 公共记忆写入、冲突消歧与条件召回

- **核心边界（设备/助手执行偏好 vs 个人喜好）与无标点 ASR 混句容错**：公共记忆仅维护面向家庭设备或语音助手的持久执行偏好，严格拒绝纯个人品味、日常事实、饮食/颜色偏好、他人称呼或非智能设备位置（例如拦截 `"我不喜欢周杰伦的歌"`、`"我不喜欢吃香菜"`、`"公司同事平时都叫我老林"`，仅放行 `"以后不要给我推周杰伦的歌"`、`"以后音箱音量上限别超过35"`、`"以后你直接称呼我老林"` 等设备/助手执行规则）。规则层（`src/shared.rs` + 6 语 `config/policies/*.toml`，移除 `media_negative` 跨领域旁路、收紧裸时间/默认泛词并收敛 `eligible_shared_upserts` 精确映射）与 V2 提示词层（`prompts/v2/extract_public_memory.md`、`prompts/v2/en/extract_public_memory.md`，V1 原提示词保持封存不动）形成双重防线。针对无标点语音转写（ASR）混句场景，规则层新增三项零退化结构增强：① **引号感知 6 语口语话题切换拆分（`split_spoken_topic_pivots`）**：在 `sentences_with_boundaries` 中识别 6 语口语转折词（中文需前缀标点/空格/语气词保护以避开 `"核对了"` 等动词，拉丁 5 语如 `by the way`/`übrigens`/`au fait`/`a proposito`/`por cierto`）且自动跳过成对引号内部内容，避免句尾天气问句连坐整句偏好，同时 `admits` 与 `blocked_context` 支持对整句 `evidence` 按子句逐一校验（凭据/密码仍整句无条件拦截）；② **强守卫中文礼貌请求尾词剥离（`strip_zh_polite_request_tag`）**：仅当句中不含 `?`/`？` 或疑问/假设词（`是不是/是否/如果/请问/能不能/能否/可否/要不要/为什么/怎么会` 等）、非谓语形容词收尾且含明确指令信号时，剥离末尾无标点礼貌请求尾词（`行吗/好吗/可以吗/好不好呀` 等）；③ **德语复合音量词与英语口语寒暄前缀兼容**（`de.toml` 支持 `*lautstärkelimit/obergrenze`、`en.toml` 支持句首问候后接 `call me`）。
- **按需上下文筛选（`eligible_shared_upserts` + 多语言 BM25）**：维护公共记忆时不再将全部 6 类存量记忆全量塞入 LLM，而是由 `extraction::public::select_existing_shared_for_prompt` 结合 `eligible_shared_upserts` 与多语言 BM25（`retrieval::bm25_scores_for_texts_lang`）按需组装 `existing_shared`：命中的单例类（`media_preferences`、`volume_preference`、`locale_preference`）仅送自身 1 条；多条目类（`device_aliases`、`clarification_defaults`、`reply_preferences`）按精确键命中 + BM25 降序取前 8 条（0 词面命中兜底最多 3 条）；跨类仅在精确键命中或泛遗忘时补充最多 4 条，全局封顶 24 条。入库准入仍基于全量快照做单条目增量更新/删除，未送入条目 100% 保持原样不丢失，并在 `extraction.public_memory` Langfuse Span 中记录 `context_total` / `context_sent`。
- **六类固定结构**：`device_aliases`、`clarification_defaults`、`media_preferences`、`volume_preference`、`locale_preference`（6 语）、`reply_preferences`。
- **语义容错兜底、别名方向纠偏与极性冲突消解**：
  - 已取消公共遗忘后置规则与 `memory_assertion_mismatch` 过严拦截，降低自然模糊改口/放弃偏好的删改漏判；
  - **`device_aliases` 双向语义规则与两层方向兜底**：针对“宝宝房就是儿童房”（正向指代：`alias=宝宝房, map=儿童房`）与“把次卧叫做宝宝房”（反向命名：`alias=宝宝房, map=次卧`）易被小模型颠倒方向的问题，在 V2 提示词（`prompts/v2/extract_public_memory.md`、`prompts/v2/en/extract_public_memory.md`）中明确正/反向语义规则与正交示例，并在 Rust 侧 `extraction::public::fix_device_alias_direction`（运行于 ID 推断之前）增加两层确定性兜底：① **存量别名保护与颠倒更新恢复**（识别已有 `alias` 避免把已有别名倒写到 `map`）；② **6 语正/反向句式检测**（含德语 VSO `bezeichnet`、西语 `llama <alias> al <target>` vs `llama al <target> <alias>` 与西/意/法 `a + 冠词` 缩合 `al/alla/au/aux`，词表维护在 `config/policies/{zh,en,de,it,fr,es}.toml`）；
  - **缺字段更新自动降级删除与字段容错**：当模型输出 `operation = "update" | "upsert"` 但对应类别核心值字段为空/缺失（如 `clarification_defaults` 缺 `clarify`、`device_aliases` 缺 `map`、`volume_preference`/`locale_preference`/`reply_preferences`/`media_preferences` 值为空）时，程序先基于别名/命令/证据/单例推断目标 `id` 并自动降级为 `operation = "delete"`；同时自动归一化自然语言 locale（`Lang::parse_relaxed`）、音量百分号/小数、未知更新 ID 重映射或转新增、缺失不变主键继承与不存在条目的删除空操作跳过；
  - `media_preferences` 中若 `like_*` 与 `dislike_*` 同时包含同一实体，在落盘与召回组装阶段均按 `create_time` 保留最新极性并自动移除冲突旧项。
- **三档安全条件召回**：无需 LLM，毫秒级确定性返回。`POST /v1/memory/public/recall` 通过 `Recall::shared_memory_with_tier_and_lang` 实施纵深双层防御（`store.shared_for_tier(scope, tier)` + 显式 `allow_user = tier.allows_user_memories()` 白名单投影）：`verified` 档位返回全 6 类（别名与澄清默认按 `query` 匹配，媒体与音量偏好在命中 `media_matched = true` 时返回，语言与回复偏好始终返回）；`unverified_voice` 与 `device_public` 仅返回 `scope_type = "home"` 的 `device_aliases` 与 `clarification_defaults`，强制将 4 类个人项置空、`media_matched = false` 并从 `revisions` 移除个人键。

## 7. 私有记忆写入：extract

每个 `(owner_id, home_id, agent_id)` 分区维护单层 `private_memories` 集合，上限 **200 条**，程序准入硬上限 **512 UTF-8 字节**（`MEMORY_TEXT_BYTES`），并在 `extract_private` 的 `limits.memory_text_bytes` 与 V2 提示词中软引导单条精炼控制在 **200 UTF-8 字节**以内（`MEMORY_TEXT_SOFT_BYTES`，超过 200B 且 ≤ 512B 时程序不做硬截断或拒收）。

- **输入、无损紧凑载荷与三路 Top 40 按需候选筛选**：提取前先过滤所有已过期条目（`validity_date < today`）；送入 LLM 的候选条目采用无损紧凑格式（剔除未用 `updated_at_ms` 与空的 `validity_date`/`recall_triggers` 字段，消息仅保 `{role, content}`，在保留全量质量 V2 提示词的前提下减少 ~35% 输入 Token 与 ~33% 端侧延迟）。当未过期记忆超过 **40 条**时，以当前 `user` 原话作为 query，调用 6 语 fielded BM25F（`text = 0.75`、`recall_triggers = 0.45`、`k1 = 1.2`、`b_text = 0.75`、`b_triggers = 0.25`）执行三路独立上限筛选：**BM25F Top 30 + 最近更新（Recent）Top 5 + 平滑衰减 Score Top 5（去重合计 ≤ 40 条）**，编排为临时标签 `c0..c39` 送入 `extract_private_memory`；提交阶段基于完整快照合并变更，未选中记忆 100% 完整保留，并在 `extraction.private_memory` Langfuse Span 中记录 `context_total` / `context_sent`。
- **操作归一、局部撤回守护、永久记忆保护与准入**：
  - 支持 `insert`、`update`、`delete`（单次最多 16 操作，超限自动截断；每操作最多 8 个源 ID）；当模型输出 `update` 且 `text` 为空时自动归一为 `delete`，当 `update` 的 `target_ids` 为空且 `text` 非空时自动转为 `insert`；
  - **复合记忆局部撤回双重防线（提示词 + `partial_retraction_guard`）**：V2 提示词（`prompts/v2[/en]/extract_private_memory.md`）明确规定仅当整条记忆全部事实失效时才用 `delete`，并新增领域正交的“复合记忆局部撤回 → `update` 仅保留未撤回事实”示例；同时代码层在 `src/extraction/private.rs`（`admit_detailed`）内置结构化守护 `partial_retraction_guard`——当模型对包含 ≥ 2 个独立并列子句的复合旧记忆输出 `delete` 或空文本 `update`，且用户仅撤回部分子句、其余独立子句零词元重叠（且非全量清空指令）时，自动拒收并返回 `ValidationFailure("partial_retraction_requires_update")`（携带精确 `cN` 标签与保留子句预览），由 `lifecycle.rs` 现有多轮结构化修复重试引导模型输出精准 `update`；同步豁免合法局部撤回 `update` 不受 `forget_is_asserted` 误丢弃；
  - **高质量原子触发词提取、清洗与 `update`/Dream 保底继承**：V2 提示词引导按“未来零字面提问视角”逐项覆盖 `text` 中全部核心事实输出 4–6 个日常口语短词；`retrieval::sanitize_triggers` 自动按 `,` / `，` / `、` / `;` / `；` / `|` / `\n` 拆分模型误拼接的多词字符串、去重、剔除正文原文并按上限 8 条安全截断；在 `extraction::private::admit_detailed` 中，若单/多目标 `update` 输出的 `recall_triggers` 清洗后为空（且未因临时 `validity_date` 剥离为独立 `insert`），代码层自动按目标顺序保底继承旧记忆的有效触发词（局部撤回更新时自动过滤与被撤回子句重叠的旧触发词防止复活；命中 `existing` 正文去重合并分支时亦合并保留 `retained.recall_triggers`）；保留凭据/密码拦截、合法快照 ID 校验与否定遗忘保护；
  - `validity_date` 经 6 语未来日期泛词解析器规范为 `YYYY/MM/DD`（永久占位词如 `"permanent"/"none"` 自动清空为 `""`），全面兼容单日 + 日内时段/具体时刻/日内范围，剥离时段/时刻后仍二次拦截历史过去日期；若模型对明确的一次性未来事件漏填 `validity_date`，程序以严格保护规则（排除周期习惯、过去时态以及德语寒暄 `"guten/schönen Morgen"` 与西语早间时段 `"por la/de la/esta mañana"` 防误判）保守补推 `infer_future_validity_date`；
  - **永久记忆覆盖保护不变量**：若本次提取的是一次性带 `validity_date` 的未来事件而 `target_ids` 指向已有永久记忆（`validity_date == ""`），程序自动将其转为独立 `insert`，防止临时日程覆盖永久家庭事实。
- **提交、显式 KV 保护、确认时间戳与 4 层容量淘汰**：`MemoryEntry` 显式携带 `namespace`、`memory_key`、`row_revision`（`is_kv_entry()` 判定显式 KV 条目）。`extract_private` 自动跳过对显式 KV 条目的 `delete`、`partial_retraction_guard`、覆写/合并及重复正文去重路径（防止误改 `validity_date` 导致过期或抹除 KV 元数据），同时保持 KV 条目对模型上下文参考与 `/recall` 完全可见；单条更新保留 ID 与访问统计，多条合并继承最高分源条目的整组统计；用户显式新增/更新同步刷新 `usage.last_confirmed_at_ms`（存于现有 `usage_json`，向后兼容；后台 Dream 整理不刷新该字段）；超出 200 条按 `compare_for_retention` 确定性淘汰：① 已过期或非法日期条目最先淘汰 → ② 活跃显式 KV 条目最高优先级（`tier = 3`）绝不被自动淘汰 → ③ 受保护持久安全/过敏/医疗/重要日程事实（`tier = 2`，`retention_protected` 或命中 6 语安全规则）→ ④ 7 天新写入/刚确认冷静期保护 → ⑤ 其余普通条目按平滑衰减 `score` 排序淘汰；使用状态字段与 `revision` 独立更新并标记用户消息已提取。

## 8. 私有记忆整理：autoDream

- **双重门控防高峰抢算力**：仅当 `dream_enabled = true`、距上次 Dream 间隔 **`≥ 24 小时`**（`DREAM_MIN_INTERVAL_MS`，首次 `last_dream_at_ms == 0` 除外）且 `private_state.changes ≥ 5` 时才调度 `dream` 任务。
- **输入、对话前置过滤与 4096 平衡双硬上限候选筛选**：
  - 全 Agent（含 `master-agent`）均支持 `autoDream`；读取游标后的公共及本 Agent 对话（`dream::page` 以 `UNION` 去重避免 `master-agent` 公共/私有同表重复计数，单条极端超长消息按 UTF-8 安全截断）及 `private_state.last_dream_at_ms`；经 `dream::filter_dialogue_messages` 仅保留有效 `user` 原话后，按 **`DREAM_DIALOGUE_TOKEN_BUDGET = 450` tokens** 保最新预算截断；
  - 过滤已过期记忆后，按**条数与 Token 双硬上限（先到为准）**筛选送审记忆：距上次 Dream 后变更种子硬封顶 **`DREAM_RECENT_CHANGED_CAP = 10`** 条 → 6 语 BM25F（`text = 0.75`、`recall_triggers = 0.45`、`k1 = 1.2`、`b_text = 0.75`、`b_triggers = 0.25`）补齐至 **`DREAM_BM25_CANDIDATES = 25`** 条 → 确定性冷记忆轮巡 **`DREAM_SCORE_CANDIDATES = 5`** 条（缺失 `recall_triggers` 优先，其次最久未审 `usage.last_reviewed_at_ms`），**总计 ≤ 30 条且累计估算 ≤ `DREAM_MEMORY_TOKEN_BUDGET = 1300` tokens**（在全量质量 V2 提示词 `~1350 tok` 下，确保 `sys + mem(1300) + dial(450) + out(1024) ≤ 4096` 绝不超窗）；载荷始终显式携带 `"recall_triggers"` 字段（即使为空 `[]`）以保障 Dream 触发词补全检出率；末页提交时若发生子集筛选即回写送审条目的 `usage.last_reviewed_at_ms`（不触碰 `access_count`/`last_accessed_at_ms`），未选中记忆 100% 保持不动，并在 `dream.apply` Langfuse Span 中记录 `memory_est_tokens` / `memory_budget_tokens` / `dialogue_est_tokens` / `dialogue_budget_tokens`。
- **安全与边界加固**：
  - **触发词放宽与不清空保底合并**：已取消 Dream `recall_triggers` 泛词校验与超 8 条硬报错，统一经 `sanitize_triggers` 清洗截断；在 `dream::apply_with_diagnostics` 应用 `triggers` 更新时，若提案清洗后为空则**原样保留既有 `recall_triggers` 绝不覆盖清零**，若非空则将新词前置并与既有有效触发词合并去重，杜绝后台 Dream 误抹已有触发词；
  - **永久记忆有效期保护**：合并多条记忆时不再对字符串做 `.max()`（避免永久记忆 `""` 与临时记忆 `"YYYY/MM/DD"` 合并后被加上过期时间），任一源为永久记忆则合并结果保持永久 `""`；
  - **证据长度上限截断**：多次合并拼接 `evidence` 时按 UTF-8 上限截断，杜绝长度膨胀引发校验死循环；
  - **冲突删除与否定遗忘保护**：取消原词面 bigram 必须重合的硬校验（防止语义矛盾被误拦）；允许基于 `replacement_id` 删除旧冲突记忆并校验 `replacement_id` 时间 ≥ 被删条目时间；但若引用的 `evidence_seqs` 命中否定遗忘（`negates_forget`），一律禁止删除；
  - **终次部分抢救（Salvage）**：前两次校验失败进入精准结构化重试；若第 3 次尝试（`attempt == 2`）仍含个别非法项，自动逐项剥离坏项并落盘所有合法的触发词、合并与删除，避免整批整理白白失败；
  - **显式 KV 条目防误删/合并与允许触发词补全**：Dream 自动跳过指向显式 KV 条目（`is_kv_entry()`）的 `deletes` 与 `merges`，并在存储提交层（`maintenance::finish`）兜底保留已有 KV 条目及其 `namespace`/`memory_key`；但允许 Dream 为显式 KV 条目补全 `recall_triggers`（不改写正文、不误递增 `row_revision`）；
  - **基础设施临时故障保游标退避重排（P1-3）**：当 `dream` 任务达到重试上限（3 次）时区分故障类型——若是基础设施/并发临时故障（`model_unavailable`、`model_circuit_open`、`deadline_exceeded`、`storage_unavailable`、`capacity_exceeded`、`dependency_unavailable`、`lease_expired`、`revision_conflict`），**绝不推进 `private_state.dream_cursor`、绝不清零 `changes` 与 `last_dream_at_ms`**，也不误报 Langfuse `job_canceled`，而是重置 `attempts = 0` 并按 60 秒退避（`next_at_ms = now + 60_000`）重回 `pending` 保留 `dream_through_seq`/`dream_start_changes` 待故障恢复后续跑；仅对确定性语义/格式坏输出（如 `invalid_model_output`）沿用单页安全跳过策略；
  - **游标快照变更校验**：Dream 启动前拷贝初始游标，完成提交或确定性跳页时比对当前游标——仅当期间无新增变化时重置，若期间已发生变更则按差量更新，绝不把未审积压对话直接清零跳过；
  - **显式消失原因与 CAS**：删除/合并在提交阶段显式区分原因，防止并发召回刷新的统计导致合法删除失败或错误复活。

## 9. 记忆召回、上下文检索与高可用保护

### 9.1 私有记忆召回（`POST /v1/memory/private/recall`）
1. 校验作用域、解析 `lang`（`resolve_api_lang`），噪声/寒暄/控家输入由多语言 `skip_recall` 前置短路。
2. **平滑 `score` 衰减与归一化热度（`src/memory.rs`）**：移除旧版 60 天 `0.25` 硬冻结地板，采用固定尺度平滑半衰期模型（`CAP = 2.0`、`SCALE = 6.0`、`HALF_LIFE = 45d`、`BASELINE = 0.10`，最近活跃时间 `last_used` 取 `created_at_ms`、`updated_at_ms`、`last_accessed_at_ms`、`last_recalled_at_ms`、`last_confirmed_at_ms` 最大值）：
   - $\text{score}(m, t) = 0.10 + \left(1.0 + \left(1 - e^{-(\max(n, 1) - 1)/6}\right) - 0.10\right) \cdot 2^{-\Delta d / 45}$
   - 固定尺度归一化热度 $U_i = \text{clamp}\left(\frac{\text{score}(m_i, t) - 0.10}{2.0 - 0.10}, 0, 1\right) \in [0, 1]$，消除旧版依赖子集 `max_decay` 导致的分值抖动。
3. **三路粗召候选池（先读近轮再构池）**：读取未过期私有记忆并叠加进程内 `TouchBuffer` 待落盘统计，同时先加载最近 3 轮私有对话（`recent_turns`），再执行三路粗召去重送入 `select_memory`：
   - **主相关性通道**：先经 6 语口语追问虚词清洗（`text_norm::strip_recall_followup_fillers`，剥离如“有什么要注意的”“watch out”“tener en cuenta”等纯对话追问虚词，保留全部领域实体）再执行 6 语 fielded BM25F（`text = 0.75`, `recall_triggers = 0.45`, `k1 = 1.2`, `b_text = 0.75`, `b_triggers = 0.25`；经 912 例跨库与零字面强干扰压测验证，`0.45` 与 `b_triggers = 0.25` 位于帕累托最优点——在保证正文精确命中压倒触发词且 0 干扰泄露/0 隐式误路由的前提下最大化零字面触发词保底召回）Top **12**（`[recall].bm25_candidates = 12`）；
   - **近期上下文通道（解隐式指代）**：提取最近 1–2 轮 `user` 对话构造上下文 BM25F 通道，补充 Top **4**（`[recall].context_candidates = 4`）；
   - **独立封顶热度通道**：按平滑 `score` 补充独立上限 Top **3**（`[recall].score_candidates = 3`）；
   - **大库防污染与小库短路**：当活跃记忆 `> 19` 条（超过三路总额）时，严格按独立 `score_candidates` 封顶，杜绝 BM25 0 命中时灌入 20–30 条无关热噪声干扰小模型；当活跃记忆 `<= 19` 条且 `score_candidates > 0` 时保留全量活跃条目并按 `BM25F -> 上下文 -> score` 顺序排布。
4. 默认模型超时预算为 **`4000ms`**（可通过 `[recall].private_memory_timeout_ms` 配置，单次请求可用 `timeout_ms` 覆盖，`<= 0` 直接跳过模型但仍加载近 2 轮用于上下文降级兜底）。
5. **乘法弱加成 + 条件上下文降级（`bm25_decay_fallback`，`< 5ms`）**：超时、熔断、模型异常、输出非法或并发 `revision` 变更时自动降级（并发回退后再统一执行 `disambiguate` 冲突消歧）：
   - **主分公式**：用有界乘法弱加成 $H_i = B_{\text{eff}}(i) \cdot (1 + 0.12 \cdot U_i)$ 替代旧版加性 `0.7*bm25 + 0.3*(score/max_decay)`，彻底避免热记忆凭高 `score` 压倒低频但精准命中的事实（如医疗/过敏/纪念日）；
   - **尺度无关分支准入与条件上下文分支（排序与准入解耦）**：排序仍使用原始 BM25F，但分支 A/B 准入先经 6 语追问虚词清洗，再按当前库理论最高 $\text{IDF}_{\max}(N) = \ln(1 + (N - 0.5)/1.5)$ 归一化为尺度无关命中分 $\tilde{B}(d)$（彻底消除无界 BM25F 在 $N=1$ 极小库误杀与大库高 IDF 碰瓷）：
     - **分支 A（`current_primary`）**：当 $\max \tilde{B}_{\text{cur}} \ge 0.18$ 且未触发弱单中文 bigram 碰瓷覆盖（仅当命中单一中文 bigram、$\max \tilde{B}_{\text{cur}} < 0.60$ 或带代词且有效词元 $\ge 3$，且满足 `has_pronoun || (cur_clean_token_count <= 6 && (cur_clean_token_count >= 2 || !cur_clean.matched_fillers.is_empty()))`——即保护无代词、无追问虚词的单双字纯话题切换词如 `"聚餐呢？"` 免被误劫持——同时上文命中 $\ge 2$ 词元且 $\max \tilde{B}_{\text{ctx}} \ge 1.8 \cdot \max \tilde{B}_{\text{cur}}$ 时才触发覆盖）时，仅在 $B_{\text{cur}} > 0$ 且 $\tilde{B}_{\text{cur}} + 0.15 \tilde{B}_{\text{ctx}} \ge 0.18$ 条目上计算 $B_{\text{eff}} = B_{\text{cur}} + 0.15 \cdot B_{\text{ctx}}$，按 `0.45 * top_score` 相对截断并返回 Top **3**（话题切换零泄漏）；
     - **分支 B（`context_fallback`）**：仅当当前句满足隐式指代/短省略准入条件（追问虚词清洗归零、`has_implicit_pronoun(query, lang)` 为真、中文 $\le 3$ 双字 / 拉丁 $\le 1$ 词干短省略追问，或触发单 bigram 弱碰瓷覆盖）时，启用折权上文分支 $B_{\text{eff}} = 0.5 \cdot B_{\text{ctx}}$（要求 $\tilde{B}_{\text{ctx}} \ge 0.22$、`0.55 * top_score` 相对截断、上限 Top **2**）；
     - **独立未命中防泄露守卫（`current_miss`）**：若当前句为无代词的独立多词元查询（中文 $> 3$ 双字 / 拉丁 $> 1$ 词干）且主通道未达 0.18 门槛，直接返回空集 `[]`，绝不误切至分支 B 泄露无关上文记忆；同时上文构造（`build_context_antecedent_query`）自动剥离日期词并支持跨 2–3 轮代词链回溯前指主体。
   - **BM25F 参数与 A/B 门限设计解析（`src/retrieval.rs`）**：
     - **完整打分公式**：对每条记忆分别按 `text` 与 `recall_triggers` 两个字段做独立长度归一化后加权合并为等效词频 $\text{ftf}$，再经 $k_1$ 饱和与库尺度无关 $\text{IDF}_{\max}(N)$ 归一化：
       $$\text{ntf}_{f} = \frac{\text{tf}_{f}}{1 - b_f + b_f \cdot \frac{\text{len}_f}{\text{avg\_len}_f}}, \quad \text{ftf} = w_{\text{text}} \cdot \text{ntf}_{\text{text}} + w_{\text{triggers}} \cdot \text{ntf}_{\text{triggers}}, \quad \tilde{B}(d) = \sum_{t \in q} \frac{\text{IDF}(t)}{\text{IDF}_{\max}(N)} \cdot \frac{\text{ftf}_t (k_1 + 1)}{\text{ftf}_t + k_1}$$
     - **5 项最终参数选择理由**：
       - `text = 0.75`（$w_{\text{text}}$）：正文字段主权重，单稀有词饱和归一化分为 `0.846`，确保正文直接命中始终严格压倒纯触发词命中；
       - `recall_triggers = 0.45`（$w_{\text{triggers}}$）：经 9 组参数 × 912 例端到端扫参选出的帕累托最优点——单稀有触发词饱和分为 `0.600`（正文单词的 `70.9%`），较旧版 `0.25`（`0.379`）在真实 4B 零字面库多召回 `+7` 例（`58 → 65/110`）且强干扰上文下 0 次误劫持至 B 分支；而若提至 `≥ 0.50`（`≥ 76.5%` 正文分），触发词噪声将突破 `0.45`/`0.55` 相对截断并在 `0.55–0.60` 引发隐式追问 B → A 误路由；
       - `k1 = 1.2`：经典 BM25 词频饱和系数，首词命中收益最大、重复词边际收益迅速收敛封顶，防止堆词霸榜；
       - `b_text = 0.75`：正文字段强长度惩罚，防止长段杂烩记忆凭借篇幅稀释后的弱命中压过简短精准记忆；
       - `b_triggers = 0.25`：触发词字段轻长度惩罚——鼓励单条记忆携带 6–8 个高质量触发词提升零字面覆盖率而不因条目数多受重罚（实测若与正文统一设为 `0.75`，富触发词压力矩阵直接暴跌 `-11` 例）。
     - **为何 `text (0.75) + recall_triggers (0.45) = 1.20 ≠ 1`**：① BM25F 字段权重是进入非线性 $k_1$ 饱和函数前的**等效词频倍率**，而非概率占比，数学上无需和为 1；② `sanitize_triggers` 已强制剔除正文已有词，对绝大多数词元两字段互斥，几乎不发生 `0.75 + 0.45` 叠加；③ 因饱和分母存在固定常数 $k_1 = 1.2$，等比例压缩回和为 1（`0.625 / 0.375`）会同步拉低正文绝对分值（`0.846 → 0.753`），锁死 `text = 0.75` 仅单调调整 `recall_triggers = 0.45` 可保证下游所有绝对门限（`0.18 / 0.22 / 0.60`）与正文排序零副作用。
     - **为何选定 A 分支底线 `0.18` 与 B 分支上文底线 `0.22`**：在 $\text{IDF}_{\max}(N)$ 归一化尺度下，1 个正文稀有词 ≈ `0.846`、1 个触发词稀有词 ≈ `0.600`、大库常见有效触发词 ≈ `0.28–0.42`、全库高频泛词碰瓷 ≈ `0.08–0.15`。
       - **A 分支底线 `NORM_CUR_FLOOR = 0.18`**：精准卡在“全库高频泛词噪声（`< 0.15`）”与“有效单触发词命中（`> 0.25`）”之间，既阻断无关泛词误入 A 分支，又保住零字面单触发词查询不跌落漏召；
       - **B 分支上文底线 `NORM_CTX_FLOOR = 0.22`**：专用于隐式追问转查近 1–2 轮上文时的候选准入；因历史对话比当前问句更长、口语杂质更多、弱词碰瓷概率更高，将门槛较 A 分支适度收严至 `0.22`（叠加更严的 `0.55` 相对截断与 Top 2 上限），确保上文确有实质关联才召回，宁缺毋滥。
6. **异步批量 `TouchBuffer`、`row_revision` CAS、ABA 纪元守卫与降级审计解耦**：前台召回命中后仅写入内存 `TouchBuffer` 并由后台按 150ms / 32 条批量事务落盘，彻底消除前台同步写锁争抢；其中**降级召回仅递增审计字段 `recall_count`，绝不递增 `access_count` 或刷新 `last_accessed_at_ms`/`last_recalled_at_ms`**，从根源斩断降级期间热度自循环（马太效应）。`TouchKey` 携带 `expected_row_revision` 并在落盘 SQL 执行 `AND row_revision = ?` CAS；按批次追踪 `active_batches`，`clear_scope` / `clear_owner` / `clear_all_homes_for_owner` / `invalidate_memory` 同步清理 `pending` 与所有 `in_flight` 批次并递增内存单调失效纪元（`scope_epochs` / `global_epoch`），防止 `rollback_in_flight` 复活旧热度并彻底阻断“同 ID 删除后以 `row_revision = 1` 重建”的 ABA 串热度竞态；`upsert_private_memory` 原地更新前先刷盘缓冲热度，全部写/删/清空/提交路径均在 `snapshot_barrier.write()` 内完成提交与失效清理，配合 `overlay_snapshot` 保持读己所写强一致。

### 9.2 私有上下文检索（`POST /v1/context/private/search`）
- 轻量多语言 `skip_context_recall` 短路纯寒暄、监控回放与常识查询（中文 `config/policies/zh.toml` 同步纳入年卡/会员/退改/手续费/胎压/充电等个人资产与设备追问词，避免误拦截）；
- **有模型路径（`search_plan` + 精炼上下文 + 宽容日期解析 + BM25F 混合精排，端侧 4B 均耗 ~1.85–1.95s / P95 ≤ 2.10s）**：
  1. **紧凑上下文窗（`search_plan_context`）与精简提示词**：送入 `search_plan` 的 `recent_turns` 过滤原始 `tool` JSON 负载、单条助手回复裁剪至 240B、全局上限 1536B；遇到完整独立句（无代词且 $\ge 5$ 词元）立刻止损不回溯更早轮次，彻底切断 4B 从陈旧轮次抄错日期或跨话题实体幻觉；同时精简中英文 `prompts/v2[/en]/search_plan.md`（压缩约 48% 体积，明确指代优先补齐实体、独立查询忽略上文、严禁未来/前文日期）并将 `search_plan` 默认输出上限收紧至 `96` tokens；
  2. **逐项宽容 `date_term` 过滤**：当 `query` 自身包含明确过去历史日期时，沿用严格 `resolve_for_lang` 三级粒度兼容（完整时刻 / 仅时段 / 仅日期，严禁把精确日期放宽至 `"上周"`/`"去年"` 等更宽范围）；当 `query` 本身不含历史日期但模型输出了合法 `keywords` 与非法/未来/前文拷贝的 `date_term`（如 `"下周"`、`"三天前"`、`"前几天"`）时，直接逐项丢弃非法 `date_term`（写入 Langfuse `context.fts5_search` Span 的 `dropped_date_terms`）并保留 `keywords` 继续执行模型检索，不再整单误判 `invalid_model_output` 降级；
  3. **抗自回声补召回与 Fielded BM25F 混合精排（`retrieval::rerank_model_context_turns`）**：
     - 放宽初查候选上限至 `clamp(max_turns*3, 24, 64)`；若模型输出的复合长词组在隐式追问下仅命中了最近一轮引导对话 `antecedent_turn_ids`（自回声）或 0 命中，自动触发 `model_fts5_supplement`（先分词补查，必要时融合双通道上下文补查，保持 `degraded: false`）；
     - 候选池经 `rerank_model_context_turns` 执行 Fielded BM25F 精排：对独立查询零上下文加权（且不剔除最近一轮），对含代词/短省略/纯日期指代追问按 `ctx_details` 交集消歧并应用相对截断（`0.55 * S_1`），遇到代词追问且零上文重叠时自动触发 `model_pronoun_context_miss` 安全切入双通道兜底；若窄日期窗口（≤ 14 天）仍 0 命中则自动放宽至日期窗兜底。
- 模型超时、熔断、不可用、直绕或输出格式异常（`invalid_model_output`）**一律自动降级**为 **无属性词表的两阶段双通道 FTS5 + Fielded BM25F 方案（`fts5_bm25_fallback`，均耗 3.1~3.5 ms）**：
  1. **Stage 0（日期窗口提取 + 闭集 6 语代词信号 + 虚词清洗）**：6 语泛词提取、单日时段/时刻吸收与包含去重 → 剥离日期片段（法语模式下阻止英语缩写 `mon` 误判）；按语言隔离检测闭集代词信号 `has_implicit_pronoun(query, lang)`；复用 6 语口语追问虚词清洗；并通过 `build_context_antecedent_query` 倒序扫描最近 3 轮对话，遇短追问/含代词轮次自动跨 2–3 轮回溯前指主体、遇完整独立句（$\ge 5$ 词元且无代词）立刻止损防串话题；
  2. **Stage 1（单事务双通道 SQLite FTS5+BM25 粗召）**：通过 `search_turns_fallback_dual_with_lang` 在单只读事务内同时获取本线程完成轮数 $N_{\text{thread}}$、通道 1（当前句 `cur_terms` 在日期窗口内 Top `max(24, max_turns*3)` 轮）与通道 2（上文 `ctx_terms` 在日期窗口内 Top `max(16, max_turns*2)` 轮），合并去重为 $\le 40$ 轮轻量候选池；
  3. **Stage 2（候选池内存 Fielded BM25F 归一化精排 & 四分支决策，`retrieval::rank_context_turns_fallback_with_trace`）**：
     - 对每轮按角色分字段加权计算 BM25F（`user` 权重 `1.0 / b=0.75`、`assistant` `0.85 / b=0.75`、`tool` `0.50 / b=0.25` 抑制 JSON 日志噪声），并按 $\text{IDF}_{\max}(N_{\text{thread}})$ 尺度无关归一化，同时过滤生成上文的源轮次防自回声拉高截断线；
     - **分支 A1（`current_context_intersect`）**：当前句命中且为含代词或短省略追问（中文 $\le 3$ 双字 / 拉丁 $\le 1$ 词干）且与上文存在交集轮次时，锁定交集轮次并用有界乘法加权 $S(t) = B_{\text{cur}}(t) \cdot (1 + 0.85 \cdot r_{\text{ctx}}(t))$ 精准消歧（无需任何属性词表即可消除跨设备同名属性干扰）；
     - **分支 A2（`current_primary`）**：独立当前查询仅在通道 1 命中集内排序（$S(t) = B_{\text{cur}}(t) \cdot (1 + 0.35 \cdot r_{\text{ctx}}(t))$、相对截断 `0.45 * S_1`），切换新话题零泄漏；
     - **分支 B（`context_fallback`）**：当前句清洗归零、弱命中、触发单中文双字弱撞覆写或“显式代词 + 零交集弱撞覆写”（`has_pronoun && intersection == 0 && cur_tokens <= 6`）时，走折权上文通道（$\tilde{B}_{\text{ctx}} \ge 0.22$、相对截断 `0.55 * S_1`、上限 `min(max_turns, 3)` 轮）；
     - **分支 C（`narrow_date_relax`）与 D（`current_miss`）**：若 A/B 无结果且存在 $\le 14$ 天窄日期窗则按日期兜底；若为无代词独立多词元未命中查询则直接返回 `[]` 防止误召上文。
  4. **Stage 3（轮次与字节裁剪 + 观测）**：按 `turn_id` 装配完整轮次并严格执行 `max_turns` / `max_bytes` 裁剪；降级响应附带 `fallback_branch` 字段，并在 Langfuse `fallback.fts5_bm25` Span 中完整上报双通道命中数、交集数、代词信号与覆写标志。

### 9.3 统一前后台分片 LLM 熔断器与 SQLite 超时中断
- **前后台分片统一熔断器（P1-1）**：`QwenModel` 按任务池内置两把隔离熔断器——`foreground_circuit`（前台召回 `select_memory` / `search_plan`）与 `background_circuit`（后台维护 `extract_*` / `dream_consolidate` / `note_*`），后台慢任务或异常熔断**绝不连坐前台召回**。`Recall::new` 通过 `Model::recall_circuit_breaker()` 直接复用 `QwenModel` 的 `foreground_circuit` 并标记 `model_managed_circuit = true`（`Recall::with_circuit_breaker` 亦以 `Arc::ptr_eq` 校验同实例所有权），彻底消除旧版 `QwenModel` 与 `Recall` 双熔断器重复计数及 `HalfOpen` 自活锁；连续 **3 次**基础设施失败（超时/连接不可用）进入 `OPEN`（初始冷却 **20s**，探测失败指数翻倍封顶 60s），`OPEN` 期间 **10ms 内直接降级**（`reason: "model_circuit_open"`）；本地未建连的非法任务或容量拒收通过 `disarm()` 释放而不误关闭半开探测。
- **SQLite 查询取消（`InterruptOnDrop`）**：读写阻塞任务注册 `rusqlite::InterruptHandle`，当 HTTP 请求或召回超时 drop future 时立即触发 SQLite 底层中断，防止慢查询堆积放大队列延迟。

### 9.4 4096 总上下文硬上限控制、纠错保底裁剪与瞬断短退避重试
针对端侧 `Qwen3.5-4B` 单 slot 上下文窗口限制与代理层偶发瞬断，`src/model.rs` 对全部 7 个模型任务建立统一硬预算与传输容错护栏：
1. **可配置总上下文硬上限（`[model].max_context_tokens`）**：默认 **`4096`**（有效范围 `1024..=131072`），约束单次模型调用的 `输入 + 输出 ≤ max_context_tokens`；配套实机校准的加权 BPE Token 估算器 `model::estimate_tokens`（CJK `0.68`、ASCII 字母/空格 `0.235`、数字 `0.40`、标点与拉丁重音 `0.38`、其他 `0.70`）。
2. **任务级输出底线保护与动态 `effective_max_tokens`**：为各任务配置适配 4096 的默认输出上限与最小保留输出底线（`dream_consolidate`: `1024/640`、`extract_private_memory`: `768/512`、`extract_public_memory`: `512/384`、`note_compress`: `1400/1024`、`note_refine`: `384/256`、`select_memory`: `64/64`、`search_plan`: `96/96`）；发送前动态计算 `effective_max_tokens = min(configured, max_ctx - est_in - 32)`，既防输出被截断又最大化输入容量。
3. **发送前优先级无损尾裁剪与末轮纠错保底（`fit_wire_messages_to_budget`，P1-5）**：当估算输入超过 `max_ctx - min_output_reserve - 96` 时，优先清理旧重试轮次、裁剪被拒助手回复、批量尾部裁剪 `memory` / `candidates`（`> 8` 时按 1/4 批删）与 `existing_shared` / `recent_turns`（兼容数组与 `{messages, truncated}` 对象）/ `dialogue`；在极端紧预算下将 `wire_messages[1]` 被拒助手文本压为 `"[omitted]"`、精简诊断块中冗余 `rejected_output`/`valid_ids` 并继续压缩首轮载荷，**严禁通过 `truncate(1)` 丢弃最后一轮纠错消息（`wire_messages[2]`）**，保持 `user -> assistant -> user` 角色交替合法。
4. **HTTP 500/400 Token 超限裁剪重试与 `429/502/503/504`/请求头前断连短退避重试（P1-5）**：
   - 若模型服务返回 HTTP `500`/`400`/`413`/`422` 且响应体命中上下文/Token 超限特征（500 软匹配显式排除代理网关/鉴权失败/无空闲 slot 报错防止误裁剪），自动执行至多 **2 轮**渐进裁剪重试（`70% -> 50%`）；
   - 对 HTTP `429`/`502`/`503`/`504`（含截断错误体）、UDS 瞬态连接错误及响应头到达前的连接中断（`AtomicBool` 判定 `headers_received == false`），在剩余截止时间满足 `remaining > backoff + 400ms` 时执行至多 **2 次**短退避重试（`150ms`、`350ms`），低预算场景立即跳过休眠防超时穿透；Langfuse `llm.<task>` Generation `metadata` 完整记录 `max_context_tokens`、`estimated_input_tokens`、`effective_max_tokens`、`proactive_trimmed`、`overflow_trim_retries`、`transient_http_retries` 与 `overflow_status`。

### 9.5 多层容错后处理与精准结构化重试引擎
为彻底消除端侧 4B 模型因格式瑕疵或局部校验失败导致的“无效重试”与任务失败，服务建立了**三层递进自愈体系**：
1. **第一层：JSON 语法与畸形恢复（`src/model/json_recovery.rs`）**：在 `json_repair` 之前先剥离 BOM、泄露的 `<think>...</think>`、Markdown 代码围栏以及小模型偶发首尾游离单反引号（`trim_matches('`')`，消除由单反引号导致的无效重试风暴），并修复 4B 常见双引号键名拼写（`""key":`）与数组内多余转义分隔引号（`[\"a\",\"b\"]`）；仅在剥离围栏后记录真实解析错误，避免重试诊断只回传无意义的 `line 1 column 1`。
2. **第二层：语义与结构后处理规范化（`src/model/output_normalize.rs` + `extraction/`）**：统一别名键/操作名、拆分误粘连触发词、将缺失核心字段的 `update` 自动推断 ID 并降级为 `delete`、将无 `target_ids` 的非空私有 `update` 转为 `insert`、按 UTF-8 边界截断超长文本，绝大多数轻度异常实现 **0 次重试直接成功**。
3. **第三层：精准结构化反馈 + 温度递进重试（`ValidationFailure` + `src/model.rs`）**：
   - 必须重试时，通过结构化 `ValidationFailure` 精确指明 `error_code`、`location`（如 `deletes[0].id`）、`problem`（例如明确指出把对话 `seq` 误填成了记忆 ID）、`how_to_fix` 与合法候选 `valid_ids`（JSON 语法重试则附带本任务 `expected_shape`）；
   - 线上请求自动去重冗余载荷（避免同份坏输出在多轮上下文与诊断块中重复塞满窗口）；
   - 重试采用**温度递增调度**：首次调用 `temperature = 0.0` 保证确定性，重试 #1 升温至 **`0.15`**、重试 #2+ 升温至 **`0.30`** 打破 4B 贪婪解码死循环；终次尝试对公共删除与 Dream 启用安全局部抢救（Salvage）。

## 10. 存储恢复与演进边界

模型推理全程不占用 SQLite 事务。后台维护依赖 `revision` CAS、任务 lease、attempt 上限（3 次）与 `owner_state.generation` 隔离，单任务失败达重试上限后安全跳过（不维护死信队列或人工审核接口，亦不阻塞后续轮次与其他租户）。

## 11. Langfuse 全链路可观测性、Prompt 统一管理与闭环评测架构

服务内置轻量、零侵入、故障开放（Fail-Open）的 Langfuse v3 集成模块（`src/langfuse.rs`）与零外部依赖 Python 评测运维工具链（`scripts/langfuse_*.py`），覆盖四大核心能力：

1. **全局总开关与零开销隔离（`[langfuse].enabled`）**：
   - 默认 `enabled = false`：不初始化 HTTP 客户端、不启动后台导出任务、不拉取远端 Prompt、产生零网络流量与零运行时开销；
   - 开启 `enabled = true` 时：仅从环境变量读取密钥（`LANGFUSE_PUBLIC_KEY` / `LANGFUSE_SECRET_KEY`，严禁硬编码或落盘日志）；若密钥缺失、网络抖动或 Langfuse 不可达，自动降级放行（Fail-Open），绝不阻塞任何前台 UDS 接口或后台维护 Worker；
   - 使用有界异步通道（`queue_capacity = 2048`）按批（`batch_size = 32` / `flush_interval_ms = 2000`）向 `/api/public/ingestion` 上报，关闭服务时执行优雅 `shutdown()` 冲刷；所有 `input`/`output`/`metadata`/`modelParameters`/`statusMessage`/`comment`/`tags`/`sessionId`/`userId` 均经 `SCRUB_POLICY` + 无关键词裸凭据正则（`BARE_SECRET_RE`，采用 `(?-u:\b)` ASCII 词边界兼容中英文无空格紧邻场景，覆盖 `Bearer`/`Basic`/JWT/`sk-`/`pk-lf-`/`AKIA`/`AIza`/`gh*_`/`github_pat_`/`xox*`/PEM 私钥/含密码与空用户名 DSN）+ 敏感键名黑名单（兼容蛇形、连字符、点分隔与驼峰键名如 `accessToken`/`clientSecret`）自动脱敏为 `[REDACTED_CREDENTIAL]`（即使 `capture_content = false` 亦持续对 `metadata`/`tags`/`sessionId`/`statusMessage` 脱敏）。
2. **全链路 Trace / Span / Generation 追踪（覆盖全部 8 个业务模块）**：
   - **请求入口透传**：`api.rs` 的 `observe` 中间件支持解析上游 `x-langfuse-trace-id`、`x-trace-id`、W3C `traceparent`、`x-langfuse-parent-span-id`、`x-langfuse-session-id`、`x-langfuse-tags`、`x-langfuse-run-name`，通过 `tokio::task_local!` 贯穿整个异步调用栈并在响应头回传 `x-langfuse-trace-id`；
   - **跨异步任务 Trace 串联**：`/v1/messages` 落盘后通过内存有界**真实 LRU** 索引 `TraceLinkStore`（8192 槽位、读写双向刷新序号与 `<= 2×` 懒压缩、零 SQLite Schema 变更）绑定 `(owner, home, agent, thread, turn_id, message_seq) -> TraceContext`，后台 `memory`/`summary` 维护任务自动挂接至原消息 Trace 下（`dream` 或无前置链接的任务自动按 `session_id = "{owner}:{home}:{thread}"` 建根 Trace 归组）；
   - **全模块 Span 与 LLM Generation**：完整覆盖前置过滤（`prefilter.public` / `prefilter.private` / `prefilter.recall_skip` / `prefilter.context_skip`）、公共/私有记忆提取（`extraction.*`）、全召回链路追踪（`recall.public_memory` 记录媒体词命中与 6 类计数；`retrieval.candidates` 记录三路候选分布、小库短路与 6 语追问虚词清洗 `filler_clean`；`fallback.bm25_decay` 与 `fallback.fts5_bm25` 完整记录 `filler_clean` 命中清单及全量 `gating_boundary` 边界参数——含 `bank_size`/`idf_max`/`max_cur_norm`/`max_ctx_norm`/`single_bigram_override`/相对截断丢弃/Top5 候选中继分/实体属性严格过滤/纯实体重查/窄窗放宽/纯代词轮数收紧与 `touch_reinforce_score`）、Dream 整理（`dream.apply` + `salvaged` 评分）、精炼笔记与 4KB 压缩（`notes.refine` / `notes.compress`）、私有上下文 FTS5 检索（`context.fts5_search`）以及每次 LLM 调用（`llm.<task>`，携带 `promptName`、`promptVersion`、`modelParameters`、`usage` token 统计、`queue_ms`、`io_ms`、`retry_round` 及熔断事件 `llm.circuit_open.<task>`）；
   - **自动质量与异常评分**：自动附带 `latency_ms`、`health_ok`、`degraded`、`circuit_open`、`retry_count`、`job_canceled` 评分，并在异常/降级/重试耗尽时自动打上 `badcase` 标签。
3. **Prompt 统一版本管理与回滚**：
   - 全部 14 组系统提示词（7 任务 × `zh`/`en`）以 `agent-session/{task}/{zh|en}` 命名托管至 Langfuse Prompt Management（V1 保留 `v1-archived` 标签，V2 默认打 `v2` + `production` 标签）；
   - 开启 `[langfuse].prompt_management_enabled = true` 后，`QwenModel` 按 TTL 缓存（默认 300s）热拉取指定 `prompt_label`（如 `production` / `staging`），网络异常时自动回退至 stale 缓存或内置本地模板，并在 Generation 中精准标记 `promptName` + `promptVersion`；通过 `scripts/langfuse_prompts.py` 支持幂等推送、Diff 审计、灰度 Promotion 与秒级版本回滚。
4. **Datasets 批跑评测与线上 Bad-Case 闭环飞轮**：
   - 通过 `scripts/langfuse_eval.py` 将 6 语全模块评测集同步为 10 套 Langfuse Datasets（`prefilter`、`m1`~`m6`、`retry-stress`、`e2e-100`、`badcases`），支持 `local`/`cloud`/`mock` 三种模型后端批跑实验、关联 `dataset-run-items`、自动写入多维 Score 及版本间回归门禁对比（`compare-runs --fail-on-regression`）；
   - 通过 `scripts/langfuse_badcase.py` 形成 **拉取脱敏（`pull`）→ 确定性/实机复现（`reproduce`，支持 `replay-mock` 直接回放捕获的原始 LLM 输出并回写 `badcase_fixed` 评分）→ 确认沉淀（`promote`，归档至 `evaluation/badcases/confirmed/` 并带 `sourceTraceId`/`sourceObservationId` 溯源回写 Langfuse Dataset `agent-session/badcases`）** 的持续迭代闭环。

详细接口契约见 [API 文档](AGENT_SESSION_SERVICE_API.md)，全模块及 6 语百轮端到端实测数据、Langfuse 评测工具与验收门禁见 [测试报告与标准文档](AGENT_SESSION_SERVICE_TEST.md)。
---

## A36/A37 统一会话与记忆底座对齐架构（Schema v18，21 接口统一版）

在不退化任何既有 LLM 认知能力（6 语提取/召回/日期泛词/`autoDream`/4 KB 滚动摘要/4096 上下文预算/Langfuse 可观测）的前提下，服务采用 **Schema v18** 并将全部 HTTP over UDS 接口统一收敛至 **21 个正交接口**（原 20 接口精简底座 + 1 个零模型低延迟四源融合视图 `POST /v1/recall/fused`）：

### 1. 三档主体安全分级与家庭/用户双作用域公共记忆
- **三档主体鉴权（`src/api.rs::principal`、`src/contract.rs`）**：
  - `verified`（`x-subject-kind: user` + `x-speaker-verification: verified` + `x-openid` + `x-home-id`）：`owner_id = usr:{sha256(openid)}`，可读写本档位线程、用户级与家庭级共享记忆、Agent 私有记忆及全部认知维护与召回接口；
  - `unverified_voice`（`x-subject-kind: user` + `x-speaker-verification: device_bound_unverified` + `x-openid` + `x-home-id`）：严禁访问 `verified` 线程（含隐式旧 `turns`/`summaries` 线程，违规 `403`）、严禁读取 `scope_type='user'` 记忆或私有记忆，仅可读写 `unverified_voice` 独立语音线程与只读消费 `scope_type='home'` 家庭共享记忆（支持 `GET /v1/memory/public` 与 `POST /v1/memory/public/recall` 显式白名单投影）；
  - `device_public`（`x-subject-kind: device_public` + `x-speaker-verification: public_unverified` + `x-device-principal: dev:{home_id}:{sn}`，严禁携带 `x-openid`）：仅可读写设备自身 `device_public` 线程与只读消费 `scope_type='home'` 家庭共享记忆（支持 `GET /v1/memory/public` 与 `POST /v1/memory/public/recall` 显式白名单投影）；
  - 除 `POST /v1/memory/public/recall`（全三档只读白名单投影）外，所有其余认知维护、摘要、语义召回与私有记忆接口强制锁定 `SecurityTier::Verified`；`POST /v1/messages` 对非 `verified` 档位的 `public_writer` 仅写入 `public_threads` / `public_thread_messages`，彻底隔离未核验语音对认知表与 `autoDream` 的污染。
- **家庭/用户双作用域与单调墓碑（`src/store/migrate.rs`、`queries.rs`、`maintenance.rs`）**：
  - 家庭级类别（`device_aliases`、`clarification_defaults`）统一存放在 `(owner_id="__home__", home_id, scope_type="home")`，同家庭成员共享且跨家庭完全隔离；用户级类别（`media_preferences`、`volume_preference`、`locale_preference`、`reply_preferences`）按 `(owner_id="usr:...", home_id, scope_type="user")` 隔离；
  - `scheduling::select` 对全部 Agent 的 `kind = 'memory'` 任务统一按 `home_id` 串行（不同家庭并行，消除全 Agent 公共优先提取下同家庭跨 Agent 写 `device_aliases`/`clarification_defaults` 竞争），`summary` 与 `dream` 仍按 `(owner_id, home_id, agent_id)` 分区调度；
  - 删除共享记忆统一写单调逻辑时间 `deleted_at_ms`（7 天保留期）并单调递增 `shared_category_state.revision`，绝不删除分类状态行；v15 → v16 → v17 幂等单事务迁移自动完成家庭类别去重合并、唯一 `memory_uid` 补齐、旧 `private_kv_memories` 迁移并删除、已退休死信表清理与 `PRAGMA foreign_key_check` 校验。
- **运维合规擦除（`admin.sock`）**：统一收敛为 `POST /v1/admin/subjects/{owner_id}:purge`，拒绝保留字 `__home__`、校验可选 `raw_openid` 哈希与 `dev:{home}:{sn}` 家庭一致性、`include_home: true` 必传 `home_id`，持 `TouchBuffer::flush_lock` 单事务物理清除该主体跨全表数据（含 `owner_state` 与 `ephemeral` 轨迹）并清理全家庭内存触达缓冲。

### 2. 精简公共会话线程读写与分页
- **复合主键表结构**：`public_threads`（`PRIMARY KEY(owner_id, home_id, thread_id)`）与 `public_thread_messages`（`UNIQUE(owner_id, home_id, thread_id, message_id)` / `idempotency_key`，级联外键）。
- **核心 4 路由（`src/store/threads.rs`、`src/api/threads.rs`）**：
  - `PUT /v1/threads`（合并原创建与更新，保留 `voice`/`audio` 类型不可变更保护）；
  - `GET /v1/threads`（按 `(lastActivatedAtMs DESC, threadId DESC)` 游标分页，按档位强隔离）；
  - `DELETE /v1/threads/{thread_id}`（单线程级联删除公共消息、认知对话与摘要，保留长期记忆）；
  - `GET /v1/threads/{thread_id}/messages`（基于索引 `idx_public_thread_messages_seq` 严格按 `message_seq` 排序锚定分页并采用 `LIMIT + 1` 精确计算 `has_more`，支持 `beforeMessageId` 与 `order=asc|desc`）；
  - 统一通过 `POST /v1/messages` 完成对话消息写入（`public_writer` + `verified` 写入时自动通过 `SAVEPOINT` 同步镜像至 `public_threads` / `public_thread_messages` 并向上传播镜像错误、使用 `legacy:{agent_id}:{message_id}` 幂等键；`public_writer` + 非 `verified` 仅写入公共线程表并按 `message_seq DESC` 关联 `source_user_message_id`，绝不污染认知表）。移除了非核心 UI 细节接口（后台通知、两阶段重生成、未读红点、批量状态查询与全量批删）。

### 3. 自由轨迹表、`ephemeralSessionId` 30 分钟 TTL 与分批清理
- **私有自由轨迹表（`src/store/entries.rs`、`src/api/entries.rs`）**：`agent_private_entries` 按 `(owner_id, home_id, security_tier, agent_id, scope_key)` 五元组硬隔离，通过 `GET /v1/private-entries` 查询活跃未过期轨迹（支持 `threadId`/`ephemeralSessionId`、`limit` 与 `entryKinds` 过滤），通过 `POST /v1/private-entries` 完成写入（默认）与按作用域/类型/轮次清理（传 `clear: true`），支持有线程（`thread:{id}`，活跃上限 256 条）与无线程临时会话（`ephemeral:{id}`，TTL `<= 30 min`，单作用域上限 32 条，同主体同档位跨 Agent 上限 64 个）。
- **后台分批清理（`Store::cleanup_expired_records_with_cancel`）**：每批 `LIMIT 500`（单批后释放写锁并 `yield_now()`、响应 `CancellationToken`），定期清理过期临时轨迹与超过 7 天的共享记忆墓碑。

### 4. 统一双表记忆 CRUD、UClaw 虚拟 `.md` 桥接、`manage_memory` 开关与运维配置对齐
- **底层双表统一（`src/store/memory_crud.rs`、`src/api/memory_crud.rs`）**：所有长期记忆统一收敛至 `shared_memories`（`/v1/memory/public`）与 `private_memories`（`/v1/memory/private`）两张表，各自仅需 `GET / PUT / DELETE` + `POST .../recall` 4 个接口（统一 `snake_case` 契约）：
  - **公共记忆（`GET / PUT / DELETE /v1/memory/public`）**：严格限定 **6 类设备/助手执行偏好**（家庭级 `device_aliases`/`clarification_defaults`，用户级 `media_preferences`/`volume_preference`/`locale_preference`/`reply_preferences`）。`GET` 同时返回扁平 `memories`、按类聚合 `categories` 与可选 7 天 `tombstones`；`PUT` 合并新增与按 `memory_id`/`(category, memory_key)` CAS 更新；`DELETE` 支持 `?memory_id=...` 单条逻辑删除或 `?all=true` 清空并推进屏障；写操作**仅限 `public_writer = true` + `verified`**。
  - **私有记忆（`GET / PUT / DELETE /v1/memory/private`）**：在 `private_memories` 表扩展 `namespace`、`memory_key`、`row_revision` 及索引 `idx_private_memories_ns_key` / `idx_private_memories_ns`。`GET` 同时返回 `revision`、`memories`、`content_bytes`、`has_more` 与 `limits`；`PUT` 支持不带选择器直接新建（自动生成 `pm_<uuid>`）或按 `id`/`(namespace, memory_key)` CAS 更新；`DELETE` 支持 `?id=...`、`?namespace=...&memory_key=...` 或 `?all=true` 清空。所有 Agent 显式写入（含 UClaw 显式纯文本归档规则及虚拟 `MEMORY.md`/`USER.md` 磁盘映射）一律以**纯文本（`text: String`，上限 16 KiB）**落库，与 LLM 自动提取的私有记忆**完全一视同仁**——同等参与 `extract_private`、`autoDream` 与 `/v1/memory/private/recall`。
- **UClaw 虚拟 `.md` 桥接与 `manage_memory` 托管开关**：
  - `POST /v1/messages` 支持可选 `manage_memory`（默认 `true`），持久化在 `private_messages.manage_memory` 与 `public_messages.manage_memory` 列；
  - 为 `true` 时按既有链路自动触发记忆提取、4 KB 滚动摘要与 `autoDream`；为 `false` 时仅落库对话与 FTS5 索引，跳过入队 `memory` 与 `summary` 任务并自动排除出 `autoDream` 游标对话；
  - UClaw 等希望自主管理 `.md` 记忆但复用本服务作为存储底座的 Agent，可在写入对话时传 `manage_memory: false`，并通过 `GET/PUT/DELETE /v1/memory/private` 实现「假装是 `.md` 文件、底层存 SQLite 统一私有记忆表」的无感桥接。
- **健康探针与运维配置**：`GET /healthz` 统一承担存活探针，传 `?ready=true` 校验 SQLite 与模型 UDS 连通性（替代原 `/readyz`）；`src/config.rs` 与 `src/main.rs` 支持 `--console-config` 安全展开 `${storage_path}` 及 CLI 参数覆盖；常规路由体上限 `96 KiB`，富载荷路由（`/v1/threads`、`/v1/private-entries`、`/v1/memory/public`、`/v1/memory/private`）体上限 `2 MiB`。

### 5. `select_memory` 端侧延迟优化、融合视图与通用召回加固（2026-12-22）
- **有模型私有记忆召回优化（`prompts/v2*/select_memory.md`、`src/model.rs`、`src/retrieval.rs`、`src/recall.rs`）**：
  - 精简中英文 `select_memory.md` 提示词约 53%（新增防 Prompt 注入不可信数据边界声明，完整保留第一层直连与第二层零词面关联规则），收敛 `select_memory` 默认 `max_tokens` 与 `task_min_output_reserve` 至 `64`；
  - 候选列表改为紧凑字符串映射 `"[YYYY/MM/DD] 记忆正文"`；对明确独立查询且当前句 BM25F 强命中的场景跳过冗余 `context_candidates` 与 `recent_turns` 注入，隐式追问及零/弱命中（第二层联想）仍完整保留上文与热度通道；
  - 端侧 `Qwen3.5-4B` 私有记忆召回均耗由 ~2.43–2.51s（Max 9.59s）压降至 **1.68–1.90s（P95 1.97–2.12s，Max ≤ 2.37s，全量 600 例 0 次降级）**。
- **零模型四源融合视图（`POST /v1/recall/fused`）**：
  - 强制校验 `SecurityTier::Verified` 与本 Socket `agent_id` 绑定；先单次 `store.recent(..., recent_turn_count.max(3))` 预取近轮对话（固定向私有召回提供完整 3 轮 `antecedent_slice` 并零重复查询 SQLite），再通过 `tokio::join!` 并发执行 `public_memory`、`private_memory(timeout_ms=0)` 与 `private_context(timeout_ms=0)` 并支持局部异常优雅降级（`partial_errors` + 准确聚合顶层 `degraded`）；
  - 上下文降级链路在 `format_search_result` 截断与按时间正序排序**之前**，直接在 BM25F 相关性降序阶段通过 `filter_recent_turns_preserving_relevance` 剔除引导轮次自回声（内部同步放宽候选 `rank_limit`），保证最高相关历史轮次绝不被较早弱匹配挤出，并输出 `model_free: true`、`model_invocations: 0` 与 `dedup_dropped_count`，实测平均耗时 **~3.0ms（P95 4–5ms）**。
- **跨数据集暴露的 5 项通用召回与日期加固**：
  1. `build_context_antecedent_query` 增加 **30 分钟会话间隔截断**与分语种有效词元止损阈值（拉丁 `>= 2`、CJK `>= 7`），消除跨天旧轮次污染与 3 跳链过早截断；
  2. 私有记忆降级（`rank_fallback_with_context_trace_for_lang`）与上下文降级全面对称，补齐 `current_context_intersect`、`pronoun_zero_intersection_override` 与拉丁双词交集消歧（纯上文降级仍守拉丁 `<= 1`，确保 0 misroute），并移除请求路径 `.expect()`；
  3. 上下文降级新增 `antecedent_only_cur_echo` 防自回声切换、单日时段收窄（`narrow_day_range_by_tod` 含精排为空退回全天重查）与中文裸时段词复合/日程问句守卫（防止“夜间睡眠模式”“下午几点出发”误触发当天过滤）；
  4. 新增跨型号字母数字编码冲突护栏（`extract_alnum_identifiers` 归一化连字符，独立查询与文档编码互不相交时直接拦截，如 `SQ832` vs `NH968`、`R5` vs `A7M4`）；
  5. 优化 `private_policy`：支持口语化设备/媒体指令（如“帮我开灯”“在客厅放点爵士乐，声音调小一点”）精准拦截，同时放行含字母数字型号编码、6 语第一人称及明确查库动词的真实个人提问。
- **已知架构边界（已在测试报告中如实披露）**：
  1. 无模型纯词汇降级在高重叠未见新品牌负例（如 `Bosch` vs `Viessmann`、`Eurostar` vs `TGV`）上存在词汇碰撞上限，强拒答需求应启用带模型路径；
  2. 72 条以上大库且含高热干扰项时，纯词面+热度粗召（`12+4+3`）对零词面重合的二层联想存在候选池覆盖天花板，后续演进方向为端侧多语轻量 Embedding 混合粗召。

### 6. 系统本地时间统一、Schema v18 与第二批全链路加固（2026-12-23）
- **系统本地时间统一与 DST 安全（P0）**：全部运行时日历与日期窗口计算统一收敛至系统本地时间（`chrono::Local`）；`RecallConfig::timezone` 默认改为 `"local"` 并向下兼容既有 IANA 时区配置串（仍拒绝非法值如 `"Mars"`）；`DateWindow::millis` / `millis_local` 通过 0..=3 小时步进防御夏令时（DST）午夜春跳空洞，全链路 `.single()` 统一替换为 `.earliest()`。
- **Schema v18 迁移与存储域解耦**：
  - `migrate_v17_to_v18`（含 `PRAGMA busy_timeout = 5000`）：放宽 `summaries` 表字节约束至 `CHECK(length(CAST(text AS BLOB))<=65857)` 解除 `summary_max_bytes > 4417` 写库报错；以部分唯一索引 `jobs_active_unique ON jobs(...) WHERE state IN ('pending','running','dead')` 替代整表唯一约束（允许 `done`/`canceled` 后重排同时保留 `dead` 防绕过）；新增 `idx_public_thread_messages_seq` 并修正 v16→v17 迁移按 `updated_at_ms DESC` 截断上限；
  - 彻底解耦 `user_shared_barrier`、`home_shared_barrier` 与 `private_barrier`：用户 A 执行家庭擦除或清空公共记忆绝不取消/撤销用户 B 或非公共 Agent（`uclaw`/`ha_agent`）的私有提取任务，写入提交按各自作用域屏障精准裁决；
  - 完善公共/私有 CRUD 契约：后台公共写入自动派生并持久化 `memory_key`，单例类别（`volume_preference`/`locale_preference`）在冲突与容量校验之前先软删旧单例，`ON CONFLICT DO UPDATE` 对派生键类别覆盖陈旧 `memory_key`；墓碑与新建分支补齐活跃键 `409 already_exists` 预检；支持独立游标 `tombstone_cursor`（`deleted_at_ms|category|id`，不传 `include_tombstones_since_ms` 亦可续页）；私有记忆全 CRUD（含 `DELETE`）统一 `128B` ID 上限、NTP 回拨单调时间戳保护、达 200 条容量前先自动清除过期行以及 7 天宽限期物理清理；
  - Dream 无变更快路径跳过全表重写与假 `revision_conflict`；`enqueue_due_dreams` 与 `dream::page` 过滤 `manage_memory = 1`、按 `last_dream_at_ms ASC` 公平调度并修复超大首消息 `bytes` 累计与空尾页问题。
- **模型传输、熔断、服务治理与 Langfuse 健壮性**：
  - `CircuitPermit::drop` 在请求取消/断连时释放 `HalfOpen` 探测位而不误记基础设施故障；超短调用预算（`< 1000ms`）超时不连坐全局前台熔断；`ModelConfig::validate` 与 `Config::validate` 启动前置校验 `token_limits.* < max_context_tokens` 及 `request_timeout_ms >= max(timeout_ms, private_memory_timeout_ms) + 1000`（`api.rs` 自动夹紧调用方超时防 Axum 504）；
  - `fit_wire_messages_to_budget` 支持 `existing_shared` 数组/对象裁剪、覆盖保留最新语义拒收诊断并保护 JSON 语法修复阶段的末轮助手输出；`SseAccumulator` 支持尾部仅含 `usage` 分片与显式 `"error"` 分片报错；`json_recovery` 支持 UTF-8 字符边界安全的忽略大小写 `json`/`JSON` 围栏剥离与 `standard_repair` 优先顺序；`output_normalize` 拒绝将未知 `operation` 静默转为 `"insert"` 且保留缺 `"ids"` 的非空 `select_memory` 对象触发降级；
  - 进程启动接入 `default_lang` 端到端贯穿与周期 `wal_checkpoint_passive()`；优雅关机按 `cancel -> unlink sockets -> 10s drain -> flush_touches -> langfuse.shutdown()` 严格收口；`max_connections` 拒绝增加采样告警日志；
  - Langfuse 导出器并发收集全部 `Flush`/`Shutdown` 确认避免吞掉关闭信号，检查 HTTP `207` 部分写入错误，Prompt 热拉取将完整响应体纳入 1500ms 超时并增加 30s 负缓存（并发锁内保鲜已有 `Hit` 不被滞后失败覆盖），且支持注入自定义 `Arc<Policy>` 脱敏器。
- **策略、提取、日期、笔记与召回质量加固**：
  - 缓存共享只读 `Policy::default_cached()` 消除热路径重复编译；公共与私有凭据检测豁免实体设备词 `密码锁`（仍严拦 `密码锁密码`）；收紧 6 语 `volume_domain` 移除泛化词误伤；收紧中文否定删除正则防跨逗号及 `别名`/`特别`/`别的` 等复合词误杀；放行 6 语礼貌删除问句（含中文 `你...把...删掉吗`）同时在整句级严守条件假设与临时上下文拦截；
  - 公共提取同轮 `(category, id)` 合并保留 `initial_ids`/`reserved_ids` 避免删除后复用旧 ID 或向 SQLite 下发不存在的新建 ID 删除；私有提取以 `update` 命中显式 KV 条目时保留 KV 原样并新增非 KV 事实，对 Prompt 中 KV 预览做 `512B` 封顶；Dream 预算裁剪改用跳过超大条目（`continue`）防饿死后续条目并完善 Salvage 冲突整组回滚；
  - 日期引擎收窄意语 `in_m` 为全拼月份（消除英文 `"a set"` 劫持为 9 月），修复西/意 `"15 ago"` 与德语 `"vor 3 Tagen um 10 Uhr"` 守卫，`infer_future_validity_date` 增加长期状态切换/过敏词保护并在 `clause_around` 支持拉丁句末 `.` 分句；
  - `note_compress` 按 `max_bytes` 动态计算 65% 目标阈值、仅对 `Role::User` 检凭据、允许 `[YYYY-MM-DD]` 前缀、终次尝试在 `call()` 返回 `Error::ModelOutput` 时同样触发兜底淘汰并保留至多 35% 历史摘要前缀；
  - 召回层为 6 语 Snowball `Stemmer` 引入 `thread_local!` 缓存，修复垂直领域全库高词频（`50% < df < 100%`）BM25F 退化，升级拉丁词边界消歧支持变音符号（`Müller`/`Möller`）与后缀重叠词对（`Anna`/`Hanna`），并在高置信度 LLM 检索计划命中时防止无关上一轮覆盖结果；直连降级跳过冗余三路粗召扫描，同时在 Langfuse 开启时仍轻量补齐 `retrieval.candidates` 观测节点（标记 `bypassed_for_fallback: true`）。

### 7. 上线前终审 P0-1 ~ P0-6 精准止血加固（2026-12-24）
- **P0-1 超长 `.md`/显式记忆全链路保护**：`select_memory` 通过 `retrieval::query_centered_preview` 对 `> 512B` 记忆构建查询居中预览（选中后返回完整正文），`extract_private`/`dream` 对全部超长记忆（含非 KV）统一 512B 封顶；`trim_json_payload_once` 优先截断超长候选文本并禁止 `force_shrink_wire_messages` 将 `select_memory`/`dream_consolidate` 缩成空集；BM25F 引入 128-token 截尾均值 `winsorized_average_length`、排除无触发词超长文档对 `avg_triggers` 的拉低，并对 `> 512B` 长文档夹紧长度比 `<= 3.5`（常规短记忆零漂移）。
- **P0-2 消除超时截止倒挂**：当底层为托管熔断器的 `QwenModel` 时，`recall.rs`、`memory_stages/mod.rs`（`+250ms`）与 `lifecycle.rs`（`+500ms`）为外层超时保护预留安全余量，确保 `QwenModel::complete` 内层超时先触发并准确结算 `foreground`/`background` 熔断器与 Langfuse ERROR Generation。
- **P0-3 公共清空分域隔离与 `master-agent` 私有保活**：`DELETE /v1/memory/public?all=true` 新增可选 `scope_type`（`user` / `home` / `all`，向下兼容省略时为 `all`），清空公共记忆不再取消 `master-agent` 的待提取 `memory` 任务；`lifecycle::process` 通过 `store.shared_barriers()` 在 Stage 1 按 `user`/`home` 屏障精准跳过已撤销公共类别并无缝放行 Stage 2 私有提取。
- **P0-4 重启租约回收与 NTP 回拨防护**：`Store::open_with_public_agent` 启动时回收遗留 `state = 'running'` 任务并夹紧超前 `next_at_ms`；`autoDream` 间隔判断容忍 `last_dream_at_ms > now` 时钟回拨；`queries::recent_before` 与 `public_recent` 改为按单调自增 `seq`/`last_seq DESC` 排序。
- **P0-5 公共误删收口（保留残缺 `update -> delete` 兜底）**：限定 `items.len() == 1` 单例删除兜底仅作用于单例类别（`volume_preference`/`locale_preference`/`media_preferences`）；当 `forgets` 强转检测到候选携带不同于旧值的非空新值时保留 `Update`/`Insert`（不误转删除），同时完整保留原残缺 `update` 自动降级 `delete` 兜底逻辑。
- **P0-6 `autoDream` 防跳过对话与 Salvage 防复活**：`store/dream.rs` 过滤 `role != 'tool'` 防止大工具返回撑爆分页；`cap_dialogue_by_token_budget` 改为按 450-token 正向分页并仅推进游标至实际送审的 `effective_end_seq`（`store/dream.rs::commit` 放行严格前推子页游标触发续页），空对话中间页跳过无效 LLM 调用；Salvage 模式遇 `bad_merge` 或源索引与 `deleted`/`touched` 重叠时整条跳过，杜绝已删记忆借合并复活。

# 会话与记忆全生命周期架构

本设计描述 `agent-session-service` 当前单层 memory 与多语言融合架构（SQLite WAL + FTS5）。私有记忆维护包含 `extract` 与 `autoDream` 两个模型角色，取消旧版三层（profile/active/outdated）及独立 verifier；公共记忆六类规则、滚动笔记摘要、多语言 6 语（中/英/德/意/法/西）检索与全链路高可用保护协同工作。

## 1. 服务与隔离

服务基于 Rust、SQLite WAL（单写连接 + 8 只读连接池）、HTTP/1.1 over Unix Domain Socket 实现，守护进程为 `ug-agent-sessiond`。每个 UDS Socket 强绑定 `agent_id`，内核 `SO_PEERCRED` 校验调用进程 UID 白名单；可信身份头（`x-subject-kind`、`x-speaker-verification`、`x-openid`、`x-home-id`）经 SHA-256 形成 `owner_id/home_id` 边界。JSON 字段不能替代可信身份或越权跨 Agent 读取。

| 数据 | 主作用域 | 跨 thread |
| --- | --- | --- |
| 公共原始对话、日常笔记 | `owner/home/thread` | 否 |
| 私有原始对话与 FTS5 索引 | `owner/home/thread/agent` | 否 |
| 公共六类记忆 | `owner/home/category` | 是 |
| 私有 memory（默认单分区 200 条上限 + 6 级免模型淘汰，显式 `.md` 豁免，FTS5 按需检索） | `owner/home/agent/id` | 是 |
| Dream 游标、门计数与记忆 revision | `owner/home/agent` | 是 |

配置中恰好一个 `[[agents]].public_writer = true` 的 Agent（标准架构下为 `master-agent`）负责公共会话线程、可配置滚动日常笔记以及显式 `PUT/DELETE /v1/memory/public`；而在 `POST /v1/messages`（`verified` + `manage_memory = true`）自动维护链路上，**全部 Agent（含 `master-agent`、`ha_agent`、`uclaw` 及后续扩展 Agent）统一执行「公共优先 → 私有回退」维护**，同时每个 Agent 均拥有各自隔离的私有记忆分区与 `autoDream`。在标准 `OpenID + threadId` 模型下，语音设备会话（`threadType = voice/audio` 或请求头 `x-session-source: voice`）默认开启长期记忆只读门控（多轮上下文与脱敏 `public_refs` 正常接力、长期记忆只读消费、零自动记忆写入以防访客/环境音误改）；客户端可通过 `GET /v1/threads?excludeVoice=true` 与音箱日常控设流清晰隔离。删除 thread 单点级联清理该 thread 的公开消息、认知对话、摘要、全部 Agent 绑定该线程的 `agent_private_entries` 自由轨迹与在途任务（写入 `thread_deletions` 墓碑），不删除跨线程沉淀的长期记忆。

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
    PubHit -->|否（拦截/空忘/空输出）| PrivPre[阶段2 私有前置过滤 + FTS5粗筛 + 自适应3档候选 14/22/32条]
    PrivPre --> Admission[evidence锚定 + 绝对日期固化 + 双维10触发词 + 局部撤回保护]
    Admission --> Commit[独立事务提交 / 仅user消息标记]
    Commit --> Memory[(private_memories + FTS5: 全Agent各自独立，无条数硬上限)]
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
- 所有写入、上下文与记忆检索接口统一接受可选 `lang` 参数（非法码返回 `400 invalid_lang`；`/v1/messages` 若顶层 `lang` 与 `messages[i].lang` 冲突亦返回 `400 invalid_lang`）。
- 统一解析入口 `resolve_api_lang(explicit, text)` 按以下顺序确定工作语言：
  1. 调用方显式传入的合法 `lang`；
  2. 轻量文本语言探针 `detect_text_lang(text)`：CJK 字符直判 `zh-Hans`，拉丁语族综合独有变音符号、语境感知共享重音（区分法语 `-ché` 与意语闭集连词）、法/意省略符前缀剥离（`l'`/`d'`/`dell'` 等）、独占与共享高频虚词矩阵以及词缀形态学打分，平分或证据不足保守返回 `None`；
  3. 探针返回 `None`（如纯编号/数字/中性短串）时统一降级为 `en`。

### 3.2 分词、词干化与策略/提示词配置
- **中文（`zh-Hans`）**：CJK 字符双字切分（bigram）+ 连续拉丁/数字词元，用于 FTS5 索引与 BM25F。
- **拉丁 5 语（`en`/`de`/`it`/`fr`/`es`）**：统一 **5 步流水线**（NFKC 规范化、小写、德语 `ß`→`ss` 与变音折叠 → 非字母数字切分 → 按语种停用词过滤 → 纯 Rust 零 C 依赖 `rust-stemmers` Snowball 词干化 → 去重词干集合），写入 FTS5 与检索侧严格同管线执行。
- **策略词表与日期语法**：前置过滤规则按语种拆分配置在 `config/policies/{zh,en,de,it,fr,es}.toml`；过去日期区间解析与未来 `validity_date` 泛词解析按语种模块化实现于 `src/dates/{zh,en,de,it,fr,es}.rs`，并统一以 NAS 本地时区（`[recall].timezone`）计算日期边界。针对**具体某一天（`start == end`）**的日期泛词，6 语统一兼容后接日内时段（如 `上午/下午/中午/凌晨/傍晚/大清早/正午/午后/黄昏/深夜` 及拉丁 5 语对应时段）、具体时刻（含中文数字、全/半角冒号 `:`/`：`、`点`/`时`、`半/整/钟/一刻/三刻/差X分/多/左右/前后/许`、`am/pm`/`Uhr`/`alle`/`h`/`a las`，并自动隔离相邻星期与时刻数字如 `上周五八点三刻`/`下周四五点`/`下周二十点`）以及日内时间范围/并列（如 `上周三上午9点到11点半`、`上周三上午和下午`），同时内置防误伤守卫（保护 `一点都不`/`下午茶`/`2点500块`/`三点建议`/`几点` 等非时刻表达）。
- **系统提示词版本与语言路由**：
  - 系统提示词统一采用 `prompts/v2/*.md`（中文）与 `prompts/v2/en/*.md`（英文）V2 双语模板（配置项 `[model].prompt_version = "v2"`）；
  - `[model].prompt_language` 支持 `"auto"`（推荐：`zh-Hans` 走中文提示词，其余 5 语走英文提示词）、`"zh"`（全语种统一走中文提示词）与 `"en"`（全语种统一走英文提示词）。

## 4. 上下文写入、轮次合同与单事务入队

- `POST /v1/messages` **统一且仅采用 `messages` 消息列表写入方式**（`1..=64` 条消息在同一 SQLite 写事务内原子校验、幂等去重与落库，并按 `turn_id` 自动合并后台任务；单条消息写入同样传入单元素数组 `messages: [{...}]`）。已彻底移除 `message` 单条请求字段与 `MessageInput.ordinal` 字段（接口开启 `#[serde(deny_unknown_fields)]`，传入遗留 `message` 或 `ordinal` 直接返回 `422`）；严格以 **`turn_id`**（非空、≤ 128 字节、无空白及控制字符）管理对话轮次，轮次内消息先后顺序严格由输入数组顺序与数据库单调自增主键 `seq` 唯一确定（存储层内部自动维护底层复合索引序号以兼容既有库结构，不再向 HTTP 请求与上下文响应暴露 `ordinal`）。推荐调用方在轮次闭环时以 `messages: [user, tool..., assistant]` 整轮提交，保障后台 `extract_private` 必然完整读到同轮 `user + assistant` 上下文。
- 轮次内首条消息必须为 `role = "user"`；中间可追加 0..N 条 `tool`（仅落 `private_messages`，不入公开视图）；收到 `assistant` 即推进该 `turn_id` 为已完成态（支持同 `turn_id` 续写多条 `assistant`，完整轮次视图自动覆盖截至最新 `assistant` 的全部消息）。
- **记忆提取仅针对 `user` 消息（全 Agent 统一「公共优先 → 私有回退」）**：写入 `user` 原话（`verified` + `manage_memory = true`）即入队 `memory` 任务，`tool` 与 `assistant` 不触发记忆抽取；`Maintenance::process` 严格先执行**阶段 1 公共记忆前置过滤与提取（含空共享库遗忘快路径）**，若产出共享变更则提交并**立即终止**（不进入私有提取与 `autoDream`），若未产出共享变更再执行**阶段 2 私有前置过滤（`private_noise`）、私有记忆提取与 `autoDream` 判定**。调度层 `scheduling::select` 对 `kind = 'memory'` 按 `home_id` 跨所有 Agent 严格串行（彻底消除多 Agent 同家庭写 `device_aliases`/`clarification_defaults` 竞争，不同家庭仍并行执行）。若为 `public_writer` 且 `[maintenance].summary_enabled = true`，写入 `assistant` 时入队该完整 `turn_id` 的 `summary` 笔记精炼任务。
- **单事务写入 + SAVEPOINT 队列保护 + 分区公平淘汰**：原话落盘、FTS5 词干索引与 `jobs` 入队在同一 SQLite 事务内完成（消除双事务漏任务窗口），入队包裹在 `SAVEPOINT` 中；若全局队列满（1024）或单分区超额，仅在超额分区内淘汰最旧 `pending` 任务或跳过本次入队，**绝不回滚原始对话落盘**。

## 5. 公共上下文与可配置滚动笔记维护

公共笔记由 `note_refine` 与 `note_compress` 两个模型角色维护（仅对 `public_writer` 完整轮次触发），并由 `[maintenance]` 两项配置动态控制：

1. **全局开关（`[maintenance].summary_enabled`，默认 `true`）**：设为 `false` 时，服务从入队（`writes.rs`）、调度认领（`scheduling.rs`，即使库内存在历史待跑 `summary` 任务亦绝不认领）、Worker 启动（`main.rs` 跳过拉起 `"summary"` Worker）到执行层（`lifecycle.rs`）全链路关闭，确保 **0 摘要任务、0 摘要模型调用**，且完全不影响公共/私有记忆与 `autoDream`。
2. **动态压缩上限（`[maintenance].summary_max_bytes`，默认 `4096`，校验范围 `1024..=65536`）**：通过 `notes::SummaryBudget::from_max_bytes`（区间钳位与防溢出 `saturating_mul`）按比例派生压缩目标、重试目标与物理存储上限 `storage_bytes = max_bytes + 320 + 1`（默认 `4417` 字节），并在 `POST /v1/context/public` 中如实上报 `summary_compression_threshold_bytes` 与 `summary_max_bytes`。维护前检查已有笔记字节数，达到 `summary_max_bytes` 时先调用 `note_compress` 压缩并由程序按两节重组。
3. `note_refine` 仅处理当前完整轮次，过滤寒暄、控家指令、百科算术等无持续价值内容；超过上限按 UTF-8 边界截断并加 `...` 追加；通过笔记 `revision` CAS 与 `through_seq` 防止重试重复追加。

## 6. 公共记忆写入、冲突消歧与条件召回

- **核心边界（设备/助手执行偏好 vs 个人喜好）与无标点 ASR 混句容错**：公共记忆仅维护面向家庭设备或语音助手的持久执行偏好，严格拒绝纯个人品味、日常事实、饮食/颜色偏好、他人称呼或非智能设备位置（例如拦截 `"我不喜欢周杰伦的歌"`、`"我不喜欢吃香菜"`、`"公司同事平时都叫我老林"`，仅放行 `"以后不要给我推周杰伦的歌"`、`"以后音箱音量上限别超过35"`、`"以后你直接称呼我老林"` 等设备/助手执行规则）。规则层（`src/shared.rs` + 6 语 `config/policies/*.toml`，移除 `media_negative` 跨领域旁路、收紧裸时间/默认泛词并收敛 `eligible_shared_upserts` 精确映射）与 V2 提示词层（`prompts/v2/extract_public_memory.md`、`prompts/v2/en/extract_public_memory.md`）形成双重防线。针对无标点语音转写（ASR）混句场景，规则层新增三项零退化结构增强：① **引号感知 6 语口语话题切换拆分（`split_spoken_topic_pivots`）**：在 `sentences_with_boundaries` 中识别 6 语口语转折词（中文需前缀标点/空格/语气词保护以避开 `"核对了"` 等动词，拉丁 5 语如 `by the way`/`übrigens`/`au fait`/`a proposito`/`por cierto`）且自动跳过成对引号内部内容，避免句尾天气问句连坐整句偏好，同时 `admits` 与 `blocked_context` 支持对整句 `evidence` 按子句逐一校验（凭据/密码仍整句无条件拦截）；② **强守卫中文礼貌请求尾词剥离（`strip_zh_polite_request_tag`）**：仅当句中不含 `?`/`？` 或疑问/假设词（`是不是/是否/如果/请问/能不能/能否/可否/要不要/为什么/怎么会` 等）、非谓语形容词收尾且含明确指令信号时，剥离末尾无标点礼貌请求尾词（`行吗/好吗/可以吗/好不好呀` 等）；③ **德语复合音量词与英语口语寒暄前缀兼容**（`de.toml` 支持 `*lautstärkelimit/obergrenze`、`en.toml` 支持句首问候后接 `call me`）。
- **按需上下文筛选（`eligible_shared_upserts` + 多语言 BM25）**：维护公共记忆时不再将全部 6 类存量记忆全量塞入 LLM，而是由 `extraction::public::select_existing_shared_for_prompt` 结合 `eligible_shared_upserts` 与多语言 BM25（`retrieval::bm25_scores_for_texts_lang`）按需组装 `existing_shared`：命中的单例类（`media_preferences`、`volume_preference`、`locale_preference`）仅送自身 1 条；多条目类（`device_aliases`、`clarification_defaults`、`reply_preferences`）按精确键命中 + BM25 降序取前 8 条（0 词面命中兜底最多 3 条）；跨类仅在精确键命中或泛遗忘时补充最多 4 条，全局封顶 24 条。入库准入仍基于全量快照做单条目增量更新/删除，未送入条目 100% 保持原样不丢失。
- **六类固定结构**：`device_aliases`、`clarification_defaults`、`media_preferences`、`volume_preference`、`locale_preference`（6 语）、`reply_preferences`。
- **语义容错兜底、别名方向纠偏与极性冲突消解**：
  - 已取消公共遗忘后置规则与 `memory_assertion_mismatch` 过严拦截，降低自然模糊改口/放弃偏好的删改漏判；
  - **`device_aliases` 双向语义规则与两层方向兜底**：针对“宝宝房就是儿童房”（正向指代：`alias=宝宝房, map=儿童房`）与“把次卧叫做宝宝房”（反向命名：`alias=宝宝房, map=次卧`）易被小模型颠倒方向的问题，在 V2 提示词（`prompts/v2/extract_public_memory.md`、`prompts/v2/en/extract_public_memory.md`）中明确正/反向语义规则与正交示例，并在 Rust 侧 `extraction::public::fix_device_alias_direction`（运行于 ID 推断之前）增加两层确定性兜底：① **存量别名保护与颠倒更新恢复**（识别已有 `alias` 避免把已有别名倒写到 `map`）；② **6 语正/反向句式检测**（含德语 VSO `bezeichnet`、西语 `llama <alias> al <target>` vs `llama al <target> <alias>` 与西/意/法 `a + 冠词` 缩合 `al/alla/au/aux`，词表维护在 `config/policies/{zh,en,de,it,fr,es}.toml`）；
  - **缺字段更新自动降级删除与字段容错**：当模型输出 `operation = "update" | "upsert"` 但对应类别核心值字段为空/缺失（如 `clarification_defaults` 缺 `clarify`、`device_aliases` 缺 `map`、`volume_preference`/`locale_preference`/`reply_preferences`/`media_preferences` 值为空）时，程序先基于别名/命令/证据/单例推断目标 `id` 并自动降级为 `operation = "delete"`；同时自动归一化自然语言 locale（`Lang::parse_relaxed`）、音量百分号/小数、未知更新 ID 重映射或转新增、缺失不变主键继承与不存在条目的删除空操作跳过；
  - `media_preferences` 中若 `like_*` 与 `dislike_*` 同时包含同一实体，在落盘与召回组装阶段均按 `create_time` 保留最新极性并自动移除冲突旧项。
- **三档安全条件召回**：无需 LLM，毫秒级确定性返回。`POST /v1/memory/public/recall` 通过 `Recall::shared_memory_with_tier_and_lang` 实施纵深双层防御（`store.shared_for_tier(scope, tier)` + 显式 `allow_user = tier.allows_user_memories()` 白名单投影）：`verified` 档位返回全 6 类（别名与澄清默认按 `query` 匹配，媒体与音量偏好在命中 `media_matched = true` 时返回，语言与回复偏好始终返回）；`unverified_voice` 与 `device_public` 仅返回 `scope_type = "home"` 的 `device_aliases` 与 `clarification_defaults`，强制将 4 类个人项置空、`media_matched = false` 并从 `revisions` 移除个人键。

## 7. 私有记忆写入：单次高保真 extract

每个 `(owner_id, home_id, agent_id)` 分区维护单层无条数硬上限的 `private_memories` 集合（同步维护 SQLite FTS5 词干倒排表 `private_memories_fts`），自动提取程序准入硬上限 **512 UTF-8 字节**（`MEMORY_TEXT_BYTES`；显式 CRUD 接口支持 `<= 16 KiB`），并在 `extract_private` 的 `limits.memory_text_bytes` 与 V2 提示词中软引导单条精炼控制在 **320 UTF-8 字节**以内（`MEMORY_TEXT_SOFT_BYTES`）。

- **原子批量轮次上下文、超预算顺序分段提取与交错式三档候选打包（v8.2 加固）**：
  - `POST /v1/messages` 统一通过 `messages` 消息列表（`1..=64` 条）单事务原子落盘；提取窗口严格锚定当前子轮次 `[min_seq .. next_user_seq)`，废除旧版 `user 1300B` / `assistant 140B/行` 暴力截尾，改为按 `[model].max_context_tokens` 分配单次消息预算（`<= 4096` 为 **`1250` tokens**、`<= 8192` 为 **`3200` tokens**、更大窗口为 **`8500` tokens**）；当单轮或单条长消息超出预算时，自动通过 `segment_extraction_batches` / `split_message_by_token_budget` 按顺序分片逐批提取，并原生支持单独处理 `Role::Assistant` 续片批次（提取其中承载的用户已确认事实，忽略助手单方客套建议）；
  - 当 `extract_public` 返回空变更时绝不盲目短路 `extract_private`（仅当无私有未覆盖子句且用户原话逐字重申 `existing_shared` 已存配置值时才免调）；
  - 分区较大时先经 `private_memories_fts` Top-128 粗筛，再启用上调后的三档候选 Token 预算（`<= 4096` 为 **`680` tokens / `10+2+2=14` 条**；`<= 8192` 为 **`1450` tokens / `16+3+3=22` 条**；更大窗口为 **`2600` tokens / `24+4+4=32` 条**），并以 **`[BM25 head, Recent, Score, BM25 tail]`** 交错优先级装入临时标签 `c0..cN`，确保紧预算下 `recent` 与高 `score` 候选绝不被饿死；提交阶段基于完整快照合并，未选中记忆 100% 原样保留。
- **单次五步认知契约、全信任模型准入与截断抢救（v8.2 去后置规则校验）**：
  - **先写 `evidence` 证据、再落盘 `text`**：V2 提示词引导模型先摘录对话证据再提炼无指代事实陈述（最多 16 操作）；
  - **绝对事件日期固化与周期习惯防污染**：`extract_private` 不抽取自动 `validity_date`；`dates::resolve_extraction_date_hints` 在预解析相对日期时自动剥离时段/钟点修饰校验裸星期并检测周期习惯词（`clause_has_recurring_cue`），防止 `"周六上午一般去健身房"` 等常态习惯被误挂一次性历史 ISO 日期；
  - **单次双维 10 触发词扩写与差集解绑继承**：单次调用产出最多 **10 个** `recall_triggers`（5 个口语同义词 + 5 个零词面场景/品类锚点）；`update` 更新记忆时先按新旧正文词元差集剥离仅归属被删事实的旧触发词，再保底继承仍有效的触发词；
  - **零后置规则否决（完全信任模型语义决策）与双级抢救**：彻底移除陈述句正则 `admits`、`forget_intent` / `user_allows_delete`、`partial_retraction_guard`、`should_convert_episodic_update_to_insert`、`speaker_attribution_lost` 等后置规则拦截，将记忆表述与 `insert / update / delete` 判定 100% 交由模型处理；当输出遇 `finish_reason == "length"` 时自动抢救已闭合 JSON 数组项，终次尝试（`attempt == 2`）启用单条目级容错落盘（Salvage）。
- **提交、显式 KV（`.md`）防后台篡改与统一 200 条容量平权**：`extract_private` 自动跳过对显式 KV 条目（`is_kv_entry()`）的后台 `delete` 或覆写（`update` 指向 KV 时保留 KV 原样并将新对话事实转为独立 `insert`）；同时取消 `.md` KV 的 `Tier 5` 容量豁免特权，`.md` KV 与所有对话记忆统一遵循单分区 `max_private_memories`（默认 `200` 条，`0` 为无上限）的 `Tier 0..4` 保留过滤与召回链路。

## 8. 私有记忆整理：autoDream

- **双重门控防高峰抢算力**：仅当 `dream_enabled = true`、距上次 Dream 间隔 **`≥ 24 小时`**（`DREAM_MIN_INTERVAL_MS`，首次 `last_dream_at_ms == 0` 除外）且 `private_state.changes ≥ 5` 时才调度 `dream` 任务。
- **输入、对话前置过滤与 4096 平衡双硬上限候选筛选**：
  - 全 Agent（含 `master-agent`）均支持 `autoDream`；读取游标后的公共及本 Agent 对话（`dream::page` 以 `UNION` 去重避免 `master-agent` 公共/私有同表重复计数，单条极端超长消息按 UTF-8 安全截断）及 `private_state.last_dream_at_ms`；经 `dream::filter_dialogue_messages` 仅保留有效 `user` 原话后，按 **`DREAM_DIALOGUE_TOKEN_BUDGET = 450` tokens** 保最新预算截断；
  - 过滤已过期记忆后，按**条数与 Token 双硬上限（先到为准）**筛选送审记忆：距上次 Dream 后变更种子硬封顶 **`DREAM_RECENT_CHANGED_CAP = 10`** 条 → 6 语 BM25F（`text = 0.75`、`recall_triggers = 0.45`、`k1 = 1.2`、`b_text = 0.75`、`b_triggers = 0.25`）补齐至 **`DREAM_BM25_CANDIDATES = 25`** 条 → 确定性冷记忆轮巡 **`DREAM_SCORE_CANDIDATES = 5`** 条（缺失 `recall_triggers` 优先，其次最久未审 `usage.last_reviewed_at_ms`），**总计 ≤ 30 条且累计估算 ≤ `DREAM_MEMORY_TOKEN_BUDGET = 1300` tokens**（在全量质量 V2 提示词 `~1350 tok` 下，确保 `sys + mem(1300) + dial(450) + out(1024) ≤ 4096` 绝不超窗）；载荷始终显式携带 `"recall_triggers"` 字段（即使为空 `[]`）以保障 Dream 触发词补全检出率；末页提交时若发生子集筛选即回写送审条目的 `usage.last_reviewed_at_ms`（不触碰 `access_count`/`last_accessed_at_ms`），未选中记忆 100% 保持不动。
- **安全与边界加固**：
  - **触发词放宽与不清空保底合并**：已取消 Dream `recall_triggers` 泛词校验与超 8 条硬报错，统一经 `sanitize_triggers` 清洗截断；在 `dream::apply_with_diagnostics` 应用 `triggers` 更新时，若提案清洗后为空则**原样保留既有 `recall_triggers` 绝不覆盖清零**，若非空则将新词前置并与既有有效触发词合并去重，杜绝后台 Dream 误抹已有触发词；
  - **永久记忆有效期保护**：合并多条记忆时不再对字符串做 `.max()`（避免永久记忆 `""` 与临时记忆 `"YYYY/MM/DD"` 合并后被加上过期时间），任一源为永久记忆则合并结果保持永久 `""`；
  - **证据长度上限截断**：多次合并拼接 `evidence` 时按 UTF-8 上限截断，杜绝长度膨胀引发校验死循环；
  - **冲突删除与否定遗忘保护**：取消原词面 bigram 必须重合的硬校验（防止语义矛盾被误拦）；允许基于 `replacement_id` 删除旧冲突记忆并校验 `replacement_id` 时间 ≥ 被删条目时间；但若引用的 `evidence_seqs` 命中否定遗忘（`negates_forget`），一律禁止删除；
  - **终次部分抢救（Salvage）**：前两次校验失败进入精准结构化重试；若第 3 次尝试（`attempt == 2`）仍含个别非法项，自动逐项剥离坏项并落盘所有合法的触发词、合并与删除，避免整批整理白白失败；
  - **显式 KV 条目防误删/合并与允许触发词补全**：Dream 自动跳过指向显式 KV 条目（`is_kv_entry()`）的 `deletes` 与 `merges`，并在存储提交层（`maintenance::finish`）兜底保留已有 KV 条目及其 `namespace`/`memory_key`；但允许 Dream 为显式 KV 条目补全 `recall_triggers`（不改写正文、不误递增 `row_revision`）；
  - **基础设施临时故障保游标退避重排（P1-3）**：当 `dream` 任务达到重试上限（3 次）时区分故障类型——若是基础设施/并发临时故障（`model_unavailable`、`model_circuit_open`、`deadline_exceeded`、`storage_unavailable`、`capacity_exceeded`、`dependency_unavailable`、`lease_expired`、`revision_conflict`），**绝不推进 `private_state.dream_cursor`、绝不清零 `changes` 与 `last_dream_at_ms`**，而是重置 `attempts = 0` 并按 60 秒退避（`next_at_ms = now + 60_000`）重回 `pending` 保留 `dream_through_seq`/`dream_start_changes` 待故障恢复后续跑；仅对确定性语义/格式坏输出（如 `invalid_model_output`）沿用单页安全跳过策略；
  - **游标快照变更校验**：Dream 启动前拷贝初始游标，完成提交或确定性跳页时比对当前游标——仅当期间无新增变化时重置，若期间已发生变更则按差量更新，绝不把未审积压对话直接清零跳过；
  - **显式消失原因与 CAS**：删除/合并在提交阶段显式区分原因，防止并发召回刷新的统计导致合法删除失败或错误复活。

## 9. 记忆召回、上下文检索与高可用保护

### 9.1 私有记忆召回（`POST /v1/memory/private/recall`）

私有记忆召回在不依赖任何端侧/云端向量化（Embedding）模型的前提下，以 **6 语四字段独立长度归一化 Fielded BM25F + 平滑热度弱加成** 为底座，构建「有模型 `select_memory` 精排（默认 `<= 4000ms`） + 无模型 `< 5ms` 确定性降级（`bm25_decay_fallback`，亦为 `POST /v1/recall/fused` 主路径）」双轨高可用架构：

1. **作用域校验、零前置拦截直通召回与防误伤分词（v8.2 加固）**：校验 `(owner_id, home_id, agent_id)` 作用域并解析 `lang`（`resolve_api_lang`）；**彻底取消 `skip_recall` / `no_recall` 前置正则短路门禁**——只要调用方请求召回接口即无条件进入检索匹配流程（纯问候语 `noise_only` 仅用于阻断误入 B 分支上文回退）；同时 `text_norm::strip_recall_followup_fillers` 将中文单字助词切分严格收缩至 10 个纯语气词（`的/了/吗/呢/啊/吧/呀/哦/哈/啦`）、保留 `今天/明天/下周/平时/偏好/规格` 等实义词并扩充 `我妈/我爸/老婆/太太/老公` 亲属同义归一，杜绝日常双字实词（如 `会议纪要/成都/太阳能/客厅茶几`）被误切。
2. **平滑半衰期 `S_hot`（`score`）衰减与固定尺度归一化热度（`src/memory.rs`，v8.1 加固）**：移除旧版 60 天硬冻结地板，采用单指数核平滑半衰期模型（`CAP = 2.0`、`SCALE = 6.0`、`HALF_LIFE = 45d`、`BASELINE = 0.10`；`is_cross_turn_confirmed(m)` 严格要求跨轮次更新/合并 `last_confirmed_at_ms > created_at_ms`，首次提取为 `None`；最近活跃时间 $t_{\text{used}}(m)$ 取 `created_at_ms`、`updated_at_ms`、`last_accessed_at_ms`、`last_recalled_at_ms` 及有效跨轮确认时间戳最大值）：
   - 有效频次 $n_{\text{eff}}(m) = \max(1, c_{\text{acc}}(m)) + \mathbb{I}[\text{is\_cross\_turn\_confirmed}(m)]$，幅值函数 $f(n_{\text{eff}}) = 1.0 + \left(1 - e^{-(n_{\text{eff}} - 1)/6}\right) \in [1.0, 2.0)$；
   - $S_{\text{hot}}(m, t) = \text{score}(m, t) = 0.10 + \left(f(n_{\text{eff}}(m)) - 0.10\right) \cdot 2^{-\Delta d_{\text{unused}} / 45}$；
   - 固定尺度归一化热度 $U_i = \text{clamp}\left(\frac{S_{\text{hot}}(m_i, t) - 0.10}{2.0 - 0.10}, 0, 1\right) \in [0, 1]$，彻底消除子集 `max_decay` 归一化引发的分值漂移。
3. **万级 FTS5 索引粗筛与三路候选池（有模型路径）**：万级大库先经 SQLite FTS5 `private_memories_fts` 倒排索引毫秒级粗筛避免全表扫描，叠加内存 `TouchBuffer` 待落盘热度并读取最近 3 轮私有对话（`recent_turns`），组装三路去重候选送入 `select_memory`（默认超时 **`4000ms`**，支持请求级 `timeout_ms` 覆盖，`<= 0` 直接进入无模型降级路径）：
   - **主相关性通道**：经 6 语口语追问虚词清洗（`text_norm::strip_recall_followup_fillers`）后执行四字段 BM25F，取 Top **12**（`[recall].bm25_candidates = 12`）；
   - **近期上下文通道**：提取最近 1–2 轮 `user` 对话构造上下文 BM25F，补充 Top **4**（`[recall].context_candidates = 4`）；
   - **独立封顶热度通道**：按平滑 `score` 补充独立上限 Top **3**（`[recall].score_candidates = 3`；活跃记忆 `> 19` 条时严格按独立 `score_candidates` 封顶防灌入热噪声，`<= 19` 条时小库短路保留全集）。
4. **四字段独立长度归一化 BM25F 核心打分模型与主分融合公式（`src/retrieval.rs`）**：
   - **四字段 BM25F 公式**：对每条记忆分别按 **正文 `text`**（$w_{\text{text}} = 0.75, b_{\text{text}} = 0.75$）、**显式键名 `memory_key`**（$w_{\text{key}} = 0.60, b_{\text{key}} = 0.25$）、**合成事件日期词元 `date`**（$w_{\text{date}} = 0.40, b_{\text{date}} = 0.15$）与 **扩展触发词 `recall_triggers`**（$w_{\text{triggers}} = 0.45, b_{\text{triggers}} = 0.25$）四个独立字段做长度归一化后加权合成为等效词频 $\text{ftf}_t$，再经 $k_1 = 1.2$ 词频饱和、高频词阻尼 $\alpha(\rho)$ 与理论最高 $\text{IDF}_{\max}(N) = \ln\left(1 + \frac{N - 0.5}{1.5}\right)$ 归一化（当命中有效查询词 $\ge 2$ 时叠加最多 `+20%` 多词覆盖度奖励 $1 + 0.20 \cdot \text{cov}$）：
     $$\text{ntf}_{f} = \frac{\text{tf}_{f}}{1 - b_f + b_f \cdot \frac{\text{len}_f}{\text{avg\_len}_f}}, \quad \text{ftf}_t = \sum_{f \in \{\text{text},\text{key},\text{date},\text{triggers}\}} w_f \cdot \text{ntf}_{f,t}$$
     $$B(d) = \sum_{t \in q} q_w(t) \cdot \alpha(\rho_t) \cdot \text{IDF}(t) \cdot \frac{\text{ftf}_t (k_1 + 1)}{\text{ftf}_t + k_1}, \quad \tilde{B}(d) = \sum_{t \in q} q_w(t) \cdot \frac{\alpha(\rho_t) \cdot \text{IDF}(t)}{\text{IDF}_{\max}(N)} \cdot \frac{\text{ftf}_t (k_1 + 1)}{\text{ftf}_t + k_1}$$
   - **有界乘法弱加成主分**：降级与融合路径采用 $H_i = B_{\text{eff}}(i) \cdot (1 + 0.12 \cdot U_i)$ 替代加性混合，确保热门寒暄记忆绝不可能凭高 `score` 压过低频但精准命中的过敏、医疗或纪念日事实；并发回退后统一经 `disambiguate` 消除近似冲突旧项。
   - **权重非归一性设计说明（为何字段权重之和不为 1）**：BM25F 字段权重是进入非线性饱和函数 $\frac{\text{ftf}(k_1+1)}{\text{ftf}+k_1}$ 前的**等效词频倍率**而非概率分布；且 `sanitize_triggers` 已强制剔除正文已有词元，各字段词元高度正交；锁死 `text = 0.75`（单稀有词归一化饱和分 `0.846`）并将 `recall_triggers` 定于 `0.45`（单稀有触发词饱和分 `0.600`，正文词的 `70.9%`，经 9 组参数 × 912 例压测选出的帕累托最优点），既保证正文直接命中严格压倒触发词命中，又避免等比例缩放拉低绝对归一化门限（`0.18 / 0.22 / 0.45 / 0.55`）。
5. **异步批量双模态 `TouchBuffer`（`MAX_RECALL_TOUCH_BATCH = 16`）、纯 BM25F 五重锚点强化门禁与 6 小时冷却防刷（v8.1 加固）**：前台命中仅写内存 `TouchBuffer`（单次支持最多 `16` 条槽位批量记录，确保 10~12 槽位多跳/枚举召回 `access_recorded = true`）并按 `150ms / 32 条` 批量落盘：
   - **有模型路径与显式 `touch`（`direct_access_delta`）**：无冷却直接累加 `access_count` 并推进访问时间戳；
   - **纯 BM25F 降级/直通主路径（`cooled_reinforce_ts` + `trace.reinforced_ids` 五重门禁）**：所有返回条目均递增审计计数 `recall_count`；仅当候选同时满足 **① 主分支（`current_primary` / `current_context_intersect`）、② 一跳主排序准入（排除 `standing_preference_supplement` 画像补齐、二跳 `hop2_ids` 与枚举泛词补齐）、③ 未加权当前句原始排名 Top-1（或与 Top-1 紧咬 `>= 0.70 * top1_raw` 且 `norm >= 0.55` 的 Top-2）、④ 命中主字段（`text / key / date`，严禁纯触发词擦边自强化）且 `norm >= 0.48`、⑤ 命中 `>= 2` 词元（或非中文双字强词 `norm >= 0.52`）** 时，才在 **6 小时冷却窗口（`21,600,000 ms`，并发 150ms 批次自动幂等去重）** 保护下对真实被追问的核心锚点记忆执行 `+1` 有效 `access_count` 强化，既使纯 BM25F 生产模式下高频真实访问的核心记忆获得保活信号，又 100% 杜绝多槽位陪跑项与画像补充项产生马太效应自激膨胀；同时保留 `AND row_revision = ?` CAS 与 `scope_epochs / global_epoch` ABA 纪元守卫。

针对纯词汇 BM25F 在真实个人助理与长程对话中的 **6 大固有现实缺陷**（上下文省略指代、原始记忆零词面重合、跨期时序推理断裂、跨记忆多跳断链、多槽位高频词霸榜截断、开放式推荐跨品类盲区），系统设计了以下六套正交协同方案：

---

#### 9.1.1 连续对话隐式指代与话题切换场景方案（尺度无关 A/B 条件上下文路由）
- **解决的纯 BM25F 现实问题**：
  1. **隐式指代与短省略追问漏召**：多轮对话中用户常在上一轮聊完“次卧大金空调”后追问 `"那它的滤芯多久换一次？"` 或 `"有什么要注意的？"`，当前问句不含核心实体“大金空调”，纯单轮 Query BM25F 直接 0 命中；
  2. **无条件拼接上文导致话题切换串扰**：若简单把最近 1–2 轮历史拼进当前 Query，当用户突然切换新话题问 `"明天去杭州的高铁票订了吗？"`（恰好库内尚无杭州记录）时，上文的高权重实体“大金空调”会强行召回无关的空调记忆污染上下文；
  3. **极小库与大库原始 BM25 分值尺度失真**：原始 BM25 的 IDF 在 $N=1$ 单条记忆库中恒趋近低值、在万级大库中单字偶发碰撞则飙出高分，固定原始分阈值无法跨库规模稳健判定是否命中。
- **核心方案设计（`src/retrieval.rs::rank_fallback_with_context_trace_for_lang`）**：
  - **尺度无关准入归一化（准入与排序解耦）**：先执行 6 语追问虚词清洗（`strip_recall_followup_fillers`），按当前有效库规模理论最高 $\text{IDF}_{\max}(N)$ 将当前句与上文得分映射至尺度无关区间 $\tilde{B}_{\text{cur}}, \tilde{B}_{\text{ctx}}$，并通过 `build_context_antecedent_query`（带 **30 分钟会话间隔断链**、日期词剥离与跨 2–3 轮代词链回溯，遇完整无代词独立句立即止损）提取纯净前指主体：
  - **分支 A（`current_primary` / `current_context_intersect`）**：当 $\max \tilde{B}_{\text{cur}} \ge 0.18$（`NORM_CUR_FLOOR`，精准卡在全库泛词噪声 `< 0.15` 与单触发词有效命中 `> 0.25` 之间）且未触发单中文双字弱碰瓷覆写时，走当前句主通道（$B_{\text{eff}} = B_{\text{cur}} + 0.15 \cdot B_{\text{ctx}}$；若当前句含闭集代词或短省略且与上文存在交集记忆，则切入 `current_context_intersect` 消歧同名属性）；
  - **分支 B（`context_fallback`）**：仅当当前句满足**隐式指代准入条件**（虚词清洗后归零、`has_implicit_pronoun(query, lang)` 命中 6 语闭集代词、中文 $\le 3$ 双字 / 拉丁 $\le 1$ 词干短省略追问、单中文双字弱碰瓷且 $\max \tilde{B}_{\text{ctx}} \ge 1.8 \cdot \max \tilde{B}_{\text{cur}}$，或显式代词零交集覆写）时，才启用折权上文通道 $B_{\text{eff}} = 0.5 \cdot B_{\text{ctx}}$（准入底线收严至 $\tilde{B}_{\text{ctx}} \ge 0.22$，相对截断收严至 `0.55 * top_score`，严格封顶 Top **2**）；
  - **分支 C（`current_miss` 独立未命中零泄漏守卫）**：若当前句为无代词的独立多词元查询（中文 $> 3$ 双字 / 拉丁 $> 1$ 词干）且主通道 `< 0.18`，直接返回空集 `[]`，绝不回退上文。
- **防误召安全边界**：保护无代词、无追问虚词的简短纯话题切换词（如 `"聚餐呢？"`）不被单双字覆写劫持至上文；跨型号字母数字编码冲突护栏（`memory_has_disjoint_alnum_code`，如查询问 `SQ832` 而记忆存 `NH968`）直接一票否决。

---

#### 9.1.2 原始记忆零词面重合召回方案（写入期双维触发词锚定 + 四字段 BM25F + 查询期语料验证扩写）
- **解决的纯 BM25F 现实问题**：
  纯 BM25F 完全依赖查询与记忆正文存在相同词干或中文双字，面对现实中高频出现的**四类“语义直接相关但原文零词面重合”场景**彻底失效：
  1. **生理限制/禁忌 → 具体消费动作跨层提问**：原始记忆存 `"用户乳糖不耐受，喝纯牛奶会腹胀"`，用户提问 `"点拿铁咖啡要注意什么？"` 或 `"早餐饮品怎么选？"`，原文与问句无任何共同词元；
  2. **具体品牌型号 → 上位空间/用途品类提问**：原始记忆存 `"Dyson V12 备用集尘滤网收在楼梯下储物间"`，用户提问 `"家政清洁耗材放在哪个柜子？"`；
  3. **拉丁复合词拼合差异与亲属称谓异构**：如英文 `"skincare"` vs `"skin care"`、`"campground"` vs `"camp ground"`，或中英亲属俗称与书面语差异（`"老婆"` vs `"妻子"`、`"mom"` vs `"mother"`）；
  4. **人名口语昵称与正式全名词干断裂**：原始记忆记录正式全名 `"Melanie signed up for a pottery workshop"`（Snowball 词干 `"melani"`），而用户在提问时使用日常昵称 `"When is Mel's pottery class?"`（词干 `"mel"`），词干精确匹配失灵导致核心人物锚点丢失。
- **核心方案设计（写入侧 × 索引侧 × 查询侧三端协同，零额外在线 LLM 调用）**：
  1. **写入侧单次双维 `10` 触发词扩写与后台增量补全（`src/extraction/private.rs`、`src/memory_stages/dream.rs`）**：
     - `extract_private` 在**单次**模型调用中直接生成最多 **`10` 个** `recall_triggers`（`RECALL_TRIGGER_ITEMS = 10`），由 V2 提示词强制约束双维覆盖：**维度 A（最多 5 词）**覆盖口语同义词、简称与俗称；**维度 B（最多 5 词）**专门覆盖零词面关联的**受影响具体物品/餐食**（如乳糖不耐受 → `拿铁/奶茶/奶油/早餐`）及**上位场景/空间品类**（如 `清洁耗材/储物`），无需二次扩写模型调用；
     - `update` 操作未输出新触发词时自动保底继承旧记忆有效触发词（局部撤回时剔除被撤回子句关联词）；后台 `autoDream` 对缺失触发词的冷记忆与显式写入的 `.md` KV 记忆增量补全触发词；`sanitize_triggers` 自动剥离与正文重复的词元及泛化元标签（如 `"user preference"`、`"personal fact"`）。
  2. **索引侧轻长度惩罚触发词字段（`b_triggers = 0.25` vs `b_text = 0.75`）**：
     - 在四字段 BM25F 中，赋予 `recall_triggers` 权重 `0.45` 与**轻长度归一化系数 `b_triggers = 0.25`**（且 `average_trigger_length` 仅在非空触发词条目上统计均值，排除无触发词长 `.md` 文档拉低分母）。这使单条记忆携带 7–10 个跨场景触发词时不会像正文那样因词数增加而遭受重度分值稀释（实测若与正文共用 `b = 0.75`，富触发词召回矩阵直接跌落 `-11` 例）。
  3. **查询侧语料库存在性验证的复合词切分、6 语亲属同义词与专名昵称扩展（`src/text_norm.rs`、`src/retrieval.rs`）**：
     - **语料验证复合词拆分与亲属对齐（`expand_query_terms_for_corpus`）**：对查询中的复合长词尝试词素切分与相邻合并，并映射 6 语闭集核心亲属同义词；**仅当扩展出的目标词干在当前分区记忆库 `doc_df` 中真实存在且非全库泛词时才注入查询**，实现零盲目扩词污染；
     - **句中大写专名采集与唯一前缀昵称同义扩展（`collect_mid_sentence_proper_stems` + `expand_proper_nickname_synonyms`）**：建库分词时仅从**非句首**位置（德语同步排除定冠词/物主代词 `der/die/das/ein/mein...` 后的普通大写名词）提取长度 `4..=12` 的 ASCII TitleCase 专名词干集合；查询时若遇到长度 `3..=5` 的 TitleCase 短名（句首位置除非带所有格 `'s` 且非疑问/祈使停用词，否则跳过），在当前库专名集中寻找**唯一**前缀匹配的全名（要求长度差 `2..=6`，且满足 `df_nick == 0 || (df_nick <= 2 && df_full >= 4 * df_nick)`）。命中唯一专名后注入全名词干（权重 `1.0`），同时若昵称在库内偶有出现则将其权重按 $\text{clamp}\left(\frac{\text{IDF}_{\text{full}}}{\text{IDF}_{\text{nick}}}, 0.15, 1.0\right)$ 折权，防止罕见昵称 IDF 虚高盖过全名主记忆。
- **防误召安全边界**：触发词权重 `0.45` 严格低于正文 `0.75`，确保有词面重合的正文事实永远优先；昵称扩展强制要求“当前用户记忆库内唯一前缀命中”且排除句首疑问词（如 `What/When/Where/May`），出现 2 个及以上候选专名（如同时认识 `Melanie` 与 `Melissa`）时立即放弃扩展，绝不猜词串人。

---

#### 9.1.3 时序推理场景召回方案（绝对日期固化 + 异日期防覆写 + 双端无裸数字日期词元 + 析取对比均衡交错）
- **解决的纯 BM25F 现实问题**：
  在跨周、跨月、跨年的长程会话时序问答（如“哪件事先发生”“5 月 7 日去了哪里”“对比两次体检时间”）中，纯 BM25F 存在四大结构性盲区：
  1. **相对时间词随日历推移失效**：5 月 12 日对话说 `"上周五去看了牙医"`，若记忆原文只存 `"上周五"`，一个月后用户问 `"5月5日做了什么"` 或 `"5月上旬看过牙医吗"`，词面完全失配；
  2. **同主题历次事件被 `update` 覆写导致历史断代**：用户 3 月参加了陶艺体验课、7 月又报名了油画课，小模型极易把后者当作“兴趣课程状态更新”对 3 月记忆执行 `update` 覆盖，导致后续提问 `"今年先学了陶艺还是先学了油画？"` 时早期时间线已被物理抹除；
  3. **跨格式日期断裂与裸数字灾难性碰撞**：记忆落盘 `"2023-05-07"`，而用户查询 `"May 7, 2023"` 或 `"5月7号"` 时词干不通；但若直接把拆出的裸数字 `"5"`、`"7"` 建入倒排索引，又会与 `"7个人"`、`"5楼"`、`"7点半"` 发生海量假阳性碰撞；
  4. **时序先后/双事件对比查询的“单边霸榜”效应**：面对 `"Did A happen before B?"`、`"Between camping trip and pottery workshop, which was earlier?"` 或 `"我是先去京都还是先去北海道的？"`，若事件 A 词元更稀有或命中两条记忆，事件 A 会占满前排并抬高 `top_score`，导致事件 B 的记忆因得分略低被截断淘汰，下游缺少另一半时间锚点无法完成先后推理。
- **核心方案设计（Schema v21 时序全链路闭环）**：
  1. **写入侧预解析日历锚点注入、周期习惯保护与结构化日期列持久化（`dates::resolve_extraction_date_hints`）**：
     - 在调用 `extract_private` 前，程序以该轮对话真实参考日期 `ref_date` 扫描 6 语历史/未来相对时间表达（剥离时段/钟点后缀排除裸星期并对含 `平时/每周/一般/usually/every` 的周期习惯子句自动豁免，防常态习惯被污染为一次性历史日期），生成确定性 `resolved_dates` 注入模型载荷执行**三态时序卫生**，持久化至 `event_start_ymd / event_end_ymd` 列并在 `output_normalize` 中自动清洗 `YYYY-XX-XX` 等伪日期占位符。
  2. **6 语过去/今天/未来全向相对日期召回与日期残词剥离（`Calendar::extract_recall_dates_for_lang`，v8.2 加固）**：
     - 查询侧同时解析 6 语历史相对日期（`"上周/last month"`）、当日（`"今天/today"`）及**未来相对日期**（`"明天/后天/下周/下个月/tomorrow/next week/morgen/demain"` 等），在 `> 256` 大库 Stage-1 粗筛时同步通过 `query_private_by_event_window` 直取时间窗命中项防漏召，并在 BM25F 分词前使用 `stripped_query` 剥离日期区间词（避免 `"month / week"` 等残词稀释主题词权重；对纯 `"今天"` 窗口叠加 `is_today_only` 守卫防止无关技术实词查询误拉当日其他记忆）。
  3. **双端多语无裸数字日期词元合成（`dates::synthesize_date_tokens` + `extract_query_date_tokens`）**：
     - 存储写入 `private_memories_fts.date_tokens` 与内存 `TokenizedBank.date_docs`（独立字段权重 `DATE_FIELD_WEIGHT = 0.40, B_DATE = 0.15`）以及查询解析 `extract_query_date_tokens` 时，双端对称将日期归一化合成为**无歧义复合日期词元**（例如 `2023-05-07` 同步生成 `2023`、`202305`、`20230507`、`may`、`may7`、`may2023`、`5月`、`5月7日`；跨日区间同步覆盖首尾日期词元），**严禁输出任何单/双位裸日或裸月纯数字**。无论用户按 ISO 日期、英文月份还是中文月日检索，均可零碰撞精准命中 `date` 字段。
  4. **析取时序/对比查询双子查询拆分与均衡交错选入（`classify_query_mode`）**：
     - 通过 6 语比较/先后句式识别器检测 `which/what ... first|earlier|before|after|last ... or`、`between X and Y`、`先...还是先...`、`X和Y之间`、`zwischen ... und`、`entre ... et/y` 等析取比较意图，自动保留公共疑问框架并拆分为对称子查询 $(q_A, q_B)$；
     - 在 `current_primary` 主分支下分别对 $q_A$ 与 $q_B$ 独立执行 BM25F 打分（单边有效准入线 `norm_score >= 0.25`）；当两边均有有效命中时，按单边保底名额 `per_side = clamp(effective_limit / 2, 2, 3)` 执行 **`A[0] -> B[0] -> A[1] -> B[1]` 均衡交错装填**，剩余槽位再由全局排序补齐，确保比较双方的时间证据均衡召回。
- **防误召安全边界**：含明确“改到/推迟/更正”语义时正常执行原地 `update` 不产生幽灵旧日程；若拆出的子查询任一边无 `norm_score >= 0.25` 的可靠命中，则自动放弃交错、退回常规全局排序，杜绝硬凑无关记忆。

---

#### 9.1.4 多跳推理场景召回方案（受控残差驱动的二跳实体桥接扩展）
- **解决的纯 BM25F 现实问题**：
  在多跳关系推理场景中，回答问题所需的第二跳目标记忆 $M_2$ 与用户原始提问 $Q$ 往往**不存在任何共同关键实体词**，二者仅通过第一跳记忆 $M_1$ 中的中间桥接实体相连。例如：
  - $M_1$：`"姐姐林岚送了用户一台徕卡 Q3 相机作为生日礼物"`
  - $M_2$：`"徕卡 Q3 相机平时锁在书房防潮箱第二层"`
  - 用户提问 $Q$：`"姐姐送我的生日礼物放在家里什么位置？"`
  第一跳检索能凭 `"姐姐 / 生日礼物"` 高分命中 $M_1$，但 $M_2$ 既无 `"姐姐"` 也无 `"礼物"`，只有 `"徕卡 Q3"` 与 `"书房防潮箱"`——单轮纯 BM25F 对 $M_2$ 仅能命中极弱泛词甚至得 `0` 分，导致多跳链条断裂；反之，若盲目采用传统伪相关反馈（PRF）把 Top-1 记忆的所有词拿去二次检索，那么面对绝大多数原本一跳就已答完的普通单跳问题（如 `"姐姐送了我什么生日礼物？"`），也会把 `"林岚"`、`"徕卡"` 关联的所有无关记忆拖进来造成严重过召回噪声。
- **核心方案设计（受控残差门禁 + 窄带专名桥接 + 双命中与门，`src/retrieval.rs`）**：
  1. **四重严苛启动门禁（核心解决“单跳问题如何避免误触发多跳”）**：
     二跳扩展仅在同时满足以下 4 个条件时才会启动，任一不满足立即零开销短路：
     - **分支与容量条件**：当前处于 `current_primary` 主分支、分区记忆数 `entries.len() >= 8`、`effective_limit >= 3` 且一跳截断后仍有剩余槽位（`selected.len() < effective_limit`）；
     - **一跳强锚定条件（`top1_anchored`）**：一跳榜首记忆 $M_{\text{top1}}$ 的归一化分 `norm_score >= 0.45`，且至少命中 1 个文档频率 $\text{df} \le 35\% N$ 的显著锚点词（确保跳板本身高度可信，绝不从弱碰瓷记忆起跳）；
     - **非空显著查询残差条件（$U_{\text{res}} \neq \emptyset$）**：定义库内显著查询词集合 $Q_{\text{sal}} = \{t \in Q \mid 0 < \text{df}(t) \le 30\% N\}$，计算尚未被一跳榜首记忆覆盖的**残差问题词集合** $U_{\text{res}} = Q_{\text{sal}} \setminus \text{matched}(M_{\text{top1}})$。
       - 在单跳问题 `"姐姐送了我什么生日礼物？"` 中，$Q_{\text{sal}} = \{\text{姐姐}, \text{生日}, \text{礼物}\}$ 已全部被 $M_1$ 覆盖，$U_{\text{res}} = \emptyset$ → **直接判定一跳已闭环，0 次误多跳**；
       - 在多跳问题 `"姐姐送的生日礼物放在什么位置？"` 中，$M_1$ 未覆盖残差需求词 `"位置 / 放在"`（$U_{\text{res}} \neq \emptyset$）→ **精准识别信息缺口，触发二跳桥接**。
  2. **窄带 IDF × 字段 × 专名加权的桥接实体抽取（`top_bridges`）**：
     - 扫描一跳前 `1..=2` 条高置信种子记忆（`norm_score >= 0.45`）的 `text_docs ∪ trigger_docs`，过滤掉原查询已有词 $t \in Q$ 及闭集通用停用泛词（`is_generic_bridge_term`，如时间词、日常动词与泛指名词）；
     - **窄带 DF 过滤**：强制要求候选桥接词满足 $2 \le \text{df}(c) \le \max(2, \lfloor 0.12 N \rfloor)$——$\text{df} \ge 2$ 保证该实体在库内确实连接了至少两条记忆（孤立词不可能充当桥），$\text{df} \le 12\% N$ 剔除高频人物主语或常见背景词；
     - **桥接打分选优**：按 $\text{BridgeScore}(c) = \text{IDF}(c) \times w_{\text{field}}(c) \times w_{\text{proper}}(c)$ 排序（出现在正文计 `1.25`、触发词计 `0.75`，同时出现叠加；若命中 `extract_proper_or_code_terms` 大写专有名词或字母数字设备型号如 `Q3`/`V12` 再享 **`1.35x`** 专名加成），仅取 **Top-4** 最强桥接实体组成 $B_{\text{top}}$。
  3. **二跳加权检索与“桥接词 ∧ 残差词”双命中硬约束**：
     - 构造二跳查询向量 $Q_2$：桥接词 $b \in B_{\text{top}}$ 权重设为 `1.0`，未覆盖查询残差词 $r \in U_{\text{res}}$ 权重强化为 **`1.3`**；
     - **双与门准入（`hits_bridge && hits_residual`）**：二跳候选记忆不仅归一化得分须达到高门槛 **`norm_score >= 0.55`** 且无型号编码冲突，还必须**同时命中至少 1 个桥接实体 $b \in B_{\text{top}}$ 和至少 1 个原查询残差/显著词 $r \in U_{\text{res}} \cup Q_{\text{sal}}$**（例如 $M_2$ 同时命中桥接词 `"徕卡/Q3"` 与残差词 `"书房/锁在"`），最终最多补充 **`<= 2` 条**写入结果并在观测轨迹中记录 `hop2_triggered = true` 与 `hop2_ids`。
- **防误召安全边界**：仅提及桥接实体 `"徕卡 Q3"` 但讲的是“相机价格”而非“存放位置”的旁支记忆，因不满足 `hits_residual` 被直接挡在门外；二跳最多占用 2 个未满槽位，绝不挤压一跳核心证据。

---

#### 9.1.5 多槽位自适应相对截断、高频主体词阻尼与互补词救援方案
- **解决的纯 BM25F 现实问题**：
  早期的静态降级策略（硬编码 `limit = 3` + 统一 `0.45 * top_score` 相对截断）在十余轮短对话中干净利落，但在数百轮真实长程个人记忆库（`40 ~ 10,000+` 条记忆）中会暴露三大致命瓶颈：
  1. **高频主体词（核心人物名/家庭高频主题）堆叠刷分挤爆截断线**：在围绕某位家庭成员或长期项目展开的长对话中，主体词（如某人名在 50% 记忆中高频复现）若在某条长记忆中重复出现 3–4 次并碰巧叠加一个修饰词，会刷出极高的 `top_score`，导致真正记载另一半关键事实但只出现 1 次主体词的简洁记忆（得分约为 `0.24 ~ 0.42 * top_score`）被 `0.45` 相对截断一刀切误杀；
  2. **跨会话枚举统计与轨迹聚合题的物理槽位饥饿**：当用户询问 `"我今年一共去过哪些城市出差？"` 或 `"列出家里所有需要定期更换滤芯的设备"` 时，答案分散在 5–10 条独立原子记忆中，硬编码 Top 3 在信息论上不可能答全；
  3. **多面向复合提问的“偏科垄断”**：当用户一并询问 `"净水器的滤芯型号和上次更换日期"` 时，若库内有 3 条关于“滤芯型号选购对比”的记忆得分都很高，单靠总分截断会让型号记忆霸占全部名额，而唯一一条记载“更换日期”的记忆因词数少总分稍低而落选。
- **核心方案设计（`degraded_memory_limit` + `alpha_high_df` + 双层截断救援）**：
  1. **查询模式 × 记忆库规模双维自适应槽位（`degraded_memory_limit`）**：
     当调用方未显式传入 `caller_max` 锁死条数时，系统自动感知当前分区规模 `bank_size` 与 6 语查询模式分配 `effective_limit`：
     - **小库精准紧凑模式（`bank_size < 16` 且非枚举/对比/推荐）**：保持 `effective_limit = 3` 与严格 `0.45 * top_score` 相对截断（B 分支上文回退始终锁死 `0.55 * top_score` 与上限 `2` 条），维持短会话极致信噪比；
     - **开放式推荐模式（`is_open_recommendation_advice_query`）**：槽位保底提升至 `>= 6` 条；
     - **中型长会话库（`16 <= bank_size < 40`）**：自动扩展至 **`10` 条**；
     - **大型长程记忆库（`bank_size >= 40`）或 6 语枚举汇总/析取对比模式（`is_enumeration || is_disjunctive_comparison`）**：自动扩展至 **`12` 条**（小库 `<= 16` 的枚举查询还会按 Top-1 锚定的高频主题词做同主题补齐）。
  2. **高频主体词连续 IDF 阻尼与词频封顶（`alpha_high_df`）**：
     当有效库规模 $N_{\text{eff}} \ge 12$ 时，根据词元在库内的文档覆盖率 $\rho = \text{df} / N_{\text{eff}}$（FTS5 预筛部分集且 $\text{df} \ge 200$ 时同步结合分母校准）施加平滑非线性阻尼：
     $$\alpha(\rho) = \begin{cases} 1.0, & \rho \le 0.25 \\ \left(\dfrac{1.0 - \rho}{0.75}\right)^{1.5}, & 0.25 < \rho < 0.85 \\ 0.0, & \rho \ge 0.85 \end{cases}$$
     同时对所有 $\rho > 0.30$ 的高频词强制将单文档各字段词频夹紧为 $\text{tf}_f \le 1.0$——高频人名即便在单条记忆中出现 5 次也只算 1 次且 IDF 随 $\rho$ 快速衰减，彻底根治高频主体词刷爆 `top_score` 的顽疾。
  3. **多槽位分层相对截断放宽（`multi_slot_relax`）与互补显著词救援（`complementary_rescue`）**：
     - **多槽位受控放宽（`0.24 * top_score`）**：当处于 `current_primary` 主分支且 `effective_limit >= 6` 时，若候选未达 `0.45 * top_score`，但混合分满足 $H_i \ge 0.24 \cdot H_{\text{top}}$，且具备可靠独立匹配质量（`norm_score >= 0.18` 且命中非单中文双字或 $\ge 2$ 个查询词元，或单强词 `norm_score >= 0.30`），允许准入多槽位候选池；
     - **未覆盖显著查询词互补救援（`0.22 * top_score`）**：维护已入选记忆所覆盖的稀有查询词集合 `covered_salient`（仅统计 $\text{df} \le 25\% N_{\text{eff}}$ 的显著查询词）；若后续候选命中了**前排所有已入选记忆均未覆盖的全新显著查询词**（例如前排只覆盖了“滤芯型号”，该条命中了尚未覆盖的“更换日期”），且自身满足 `norm_score >= 0.30` 与 $H_i \ge 0.22 \cdot H_{\text{top}}$，立即触发互补救援选入，防止复合提问局部信息丢失。
- **防误召安全边界**：`0.24` 放宽与 `0.22` 互补救援均强制绑定 `norm_score` 绝对质量下限（`0.18` / `0.30`）且仅在 `current_primary` 分支生效；单中文双字偶然弱碰撞因不满足 `matched_non_cjk_bigram || matched_terms >= 2` 且 `norm_score < 0.30` 被严格拦截。

---

#### 9.1.6 开放式推荐查询常态偏好画像补充方案
- **解决的纯 BM25F 现实问题**：
  第 9.1.2 节的 `recall_triggers` 解决了“同领域/相邻场景的零词面联想”（写入“乳糖不耐受”时可预见扩写“牛奶/拿铁/早餐”），但在个人助理与智能家居场景（如 PrefEval 偏好评测）中存在大量**跨品类开放式推荐与决策求助查询**：
  - 用户历史沉淀了 `"对花生和芝麻严重过敏"`、`"皮肤对人工香精敏感，只买无香型个护产品"`、`"软件工具坚持选用买断制或开源方案，拒绝按月订阅"`；
  - 数周后用户提问：`"周末朋友来家里聚餐，帮我推荐几道拿手菜"` 或 `"有什么好用的笔记或效率软件推荐吗？"`。
  这类开放式提问只有 `"推荐 / 好用 / 聚餐 / 软件"` 等极宽泛的品类词或请求框架词，写入期有限的 10 个触发词不可能未卜先知穷举未来一切消费场景，导致 BM25F 出现**跨品类绝对零词面交集**；一旦漏召用户的过敏原、皮肤禁忌或消费铁律，助手给出的推荐将直接违背用户核心约束。
- **核心方案设计（6 语意图门控 + 画像净度两级过滤 + 空余槽位热度补齐，`src/retrieval.rs`）**：
  1. **6 语开放式推荐意图识别与“历史事实回查”硬否决（`is_open_recommendation_advice_query`）**：
     - 识别 6 语开放式求推荐/求建议表达（英文词边界匹配 `recommend / recommendation(s) / suggest / suggestion(s)`，以及 6 语短语 `options for me / any tips for / what should I buy|get|choose|cook|bake|wear / help me choose|pick / 推荐 / 有什么建议 / 给点建议 / 怎么挑 / 怎么选 / 买什么好 / 选哪个好 / empfehlen / vorschlag / recommand / conseill / consigli / suggerisc / recomend / sugerencia`）；
     - **历史推荐事实反查一票否决**：若查询含 `"last time / you recommended / you suggested / previously recommended / remind me / 上次推荐 / 之前推荐"`，说明用户在回查**过去某次对话中助手推荐过的具体商品名**（属于客观历史事件查询而非开放式求新推荐），立即返回 `false` 走常规事实检索，绝不用泛画像鱼目混珠；
     - **请求框架虚词降权**：确认为开放式推荐查询后，BM25F 自动将 `recommend / suggest / option / idea / tip / looking / good / best` 等纯提问框架词权重压降至 `0.12 ~ 0.35`，确保词面主通道聚焦真正的业务客体词（如 `"菜"`、`"软件"`）。
  2. **常态偏好画像三层净度过滤与两级优先级定级（`standing_preference_tier`）**：
     为防止把一次性过期琐事、代码配置或历史助手长篇回复误当作“用户个人画像”注入，系统执行严格净度提纯：
     - **饮食/用药安全追问覆盖与 `.md` KV / 带起始日持久偏好平权（v8.2 加固）**：`is_open_recommendation_advice_query` 同步覆盖 6 语饮食忌口与安全注意事项提问（如 `"点菜有什么忌口 / 做饭要注意什么 / anything to avoid ordering"`），`> 256` 大库 Stage-1 粗筛自动并入画像候选防漏筛；`standing_preference_tier` **不再排除 `.md` KV 记忆，亦不再一刀切排除带事件起始日的持久偏好转变**（如 `"2026-03-01 起戒辣并严格低嘌呤饮食"` 正常入选 Tier 2/3 画像），仅排除非偏好类一次性历史事件、助手单方套话与瞬态求购状态；
     - **Tier 2（高优显式禁忌/过敏/刚性偏好）**：正文命中 6 语显式偏好、厌恶、过敏不耐受或长期原则标记（`prefer / aversion / avoid / dislike / hate / allergic / allergy / intoleran / steer clear / gluten-free / dairy-free / vegan / vegetarian / open-source / one-time / sensitive to / favorite / love / enjoy / 喜欢 / 偏好 / 讨厌 / 忌口 / 过敏 / 不耐受 / 避开 / 敏感 / 只用 / 买断 / 无香 / bevorzugt / meidet / allerg / prefere / evite / preferisce / evita / prefiere`）；
     - **Tier 1（小库常态生活背景）**：仅当分区总记忆规模 `bank_len <= 12` 时，允许通过上述三类硬排除的无日期常态个人背景作为 Tier 1 兜底；`bank_len > 12` 的中大型库仅接纳 Tier 2 显式偏好，杜绝普通客观事实混入画像。
  3. **主通道优先、仅填补未满余量的平滑热度补齐（`supplement_standing_preferences_for_advice`）**：
     - 严格坚持**词面/触发词直接命中优先**：先执行完整 BM25F 主路径与多槽位截断，确保与当前推荐品类直接相关的记忆占据前排；
     - 仅当主路径选入条数未填满槽位（`selected.len() < effective_limit`，包括主路径 0 命中场景）时，从尚未入选的合格画像候选中按 **`(tier DESC, 平滑衰减 score DESC, id ASC)`** 补充至多 **`min(4, effective_limit - selected.len())`** 条（若主路径 0 命中而由画像补齐返回，观测字段标记 `fallback_branch = "standing_preference_profile"`）。
- **防误召安全边界**：常规事实问答、设备控制与历史回查 100% 不触发画像补充；中大库仅放行含明确偏好/禁忌语义标记的无日期个人画像，且单次最多补充 4 条空余槽位，实现“有直接相关提直接相关、缺词面命中补核心画像禁忌”的零副作用协同。

### 9.2 私有上下文检索（`POST /v1/context/private/search`）
- **零前置门禁直通上下文检索（v8.2 去 `skip_context_recall`）**：只要调用方请求 `POST /v1/context/private/search`（或 `POST /v1/recall/fused` 上下文通道），即直接执行检索流水线，不再使用 `skip_context_recall` 正则前置拦截（仅对剥离日期前后均为 `noise_only` 的纯问候语阻断隐式追问 B 分支误回退）；
- **有模型路径（`search_plan` + 精炼上下文 + 宽容日期解析 + BM25F 混合精排，端侧 4B 均耗 ~1.85–1.95s / P95 ≤ 2.10s）**：
  1. **紧凑上下文窗（`search_plan_context`）与精简提示词**：送入 `search_plan` 的 `recent_turns` 过滤原始 `tool` JSON 负载、单条助手回复裁剪至 240B、全局上限 1536B；遇到完整独立句（无代词且 $\ge 5$ 词元）立刻止损不回溯更早轮次，彻底切断 4B 从陈旧轮次抄错日期或跨话题实体幻觉；同时精简中英文 `prompts/v2[/en]/search_plan.md`（压缩约 48% 体积，明确指代优先补齐实体、独立查询忽略上文、严禁未来/前文日期）并将 `search_plan` 默认输出上限收紧至 `96` tokens；
  2. **逐项宽容 `date_term` 过滤**：当 `query` 自身包含明确过去历史日期时，沿用严格 `resolve_for_lang` 三级粒度兼容（完整时刻 / 仅时段 / 仅日期，严禁把精确日期放宽至 `"上周"`/`"去年"` 等更宽范围）；当 `query` 本身不含历史日期但模型输出了合法 `keywords` 与非法/未来/前文拷贝的 `date_term`（如 `"下周"`、`"三天前"`、`"前几天"`）时，直接逐项丢弃非法 `date_term`并保留 `keywords` 继续执行模型检索，不再整单误判 `invalid_model_output` 降级；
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
  4. **Stage 3（轮次与字节裁剪 + 观测）**：按 `turn_id` 装配完整轮次并严格执行 `max_turns` / `max_bytes` 裁剪；降级响应附带 `fallback_branch` 字段。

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
   - 对 HTTP `429`/`502`/`503`/`504`（含截断错误体）、UDS 瞬态连接错误及响应头到达前的连接中断（`AtomicBool` 判定 `headers_received == false`），在剩余截止时间满足 `remaining > backoff + 400ms` 时执行至多 **2 次**短退避重试（`150ms`、`350ms`），低预算场景立即跳过休眠防超时穿透。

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

## 11. 万级无上限容量（Schema v21）、自适应多槽位召回与统一四层评测架构

1. **万级 SQLite FTS5 倒排索引与单用户默认 200 条零模型 5 级统一淘汰护栏（Schema v19 → v21，v8.2 `.md` KV 平权）**：
   - `private_memories` 新增 `event_start_ymd`、`event_end_ymd`、`temporal_kind` 事件时间列及虚拟全文索引表 `private_memories_fts`（在 `max_private_memories = 0` 无上限模式下，单分区 `10,000+` 条压测降级召回仍保持 **`< 5ms`**）；
   - 为防止系统长年运行后单用户记忆（含大量 `.md` KV 条目）膨胀跨过 `PRIVATE_FULL_LOAD_THRESHOLD = 256` 导致零词面、上下文指代、时序、多跳与开放式推荐五大场景精度衰减，`[maintenance].max_private_memories` 默认为各单用户分区 `(owner_id, home_id, agent_id)` 设定 **`200` 条统一上限**（**v8.2 已取消 `.md` KV 固定处于 Tier 5 的豁免设计**，显式 `.md` KV 记忆与自动提取对话记忆完全一视同仁，共同经过同一套 `Tier 0..4` 容量过滤与召回链路）；
   - **零额外大模型调用的拟阵路径无关 5 级确定性淘汰算法（`src/memory.rs` + `enforce_private_partition_cap_tx`）**：提取与 Dream 阶段仅做确定性 ID 排序（`enforce_limit_at(..., 0)`），统一在维护提交与显式 CRUD 事务内按配置上限 `max_private_memories`（默认 `200`）执行淘汰：
     1. **正交长效谓词拆分**：将跨有无日期均成立的核心持久事实 `is_core_durable_predicate`（6 语偏好习惯、住址/职业/学历/子女婚姻、设备型号/保修/证件/收纳位置，以及 `standing / recurring / duration_since`，不含宽泛 `never/always` 与瞬态求购）与仅对无事件日期记忆生效的 `is_undated_actor_or_identifier`（6 语亲属/宠物称谓及字母数字标识）严格正交解耦——既保护带安装日期的家电保修资产稳居 Tier 2，又确保 `> 45` 天的亲属跑腿或旧航班琐事正常降入 Tier 0 优先淘汰；
     2. **单核分类半衰期保留分 $S_{\text{ret}}(m, t, \text{today})$**：废除旧版 `recall_count` 噪声直加与加法/双曲混合双账龄惩罚，统一为单指数核 $S_{\text{ret}}(m) = 0.10 + (f(n_{\text{eff}}(m)) - 0.10) \cdot 2^{-\Delta d_{\text{eff}} / H(m)}$（对已发生历史事件以事件结束日正午 `min(now, noon(ev_end))` 校准有效起算点；非保护、非核心持久谓词的已结束历史情节采用 **$H = 21\text{d}$** 快衰减，持久事实/未到期日程/无日期记忆采用 **$H = 60\text{d}$** 慢衰减）；
     3. **有界新鲜窗口配额 `TIER3_WINDOW_CAP` 与拟阵流批等价键 $K_{\text{eff}}$**：先物理剥离显式 `validity_date` 过期项；基础层级按 **Tier 4（6 语过敏/医疗/饮食禁忌/生日纪念日安全红线）> Tier 2（未来待办 `ev_end > today`、核心持久谓词、无日期亲属/标识或 `access_count >= 2 || confirmed` 强化事实）> Tier 1（45 天内普通一次性事件与未强化无日期琐事）> Tier 0（`> 45` 天未强化历史一次性情节与助手套话）** 完备划分；对满足 7 天新建/确认或事件刚发生 `<= 7` 天及未来日程的候选，按内在基础键 $K_{\text{base}}$ 仅择优晋升前 **$W = \text{clamp}(\lfloor 0.15 \times \text{cap} \rfloor, 1, 32)$ 条（`cap = 200` 时封顶 `30` 条）** 进入 **Tier 3**，溢出突发流水自动回落至自身 `base_tier`，杜绝单日百轮闲聊洪峰冲垮一年期 Tier 2 核心画像；全局按严格全序拟阵键 $K_{\text{eff}} = (\text{active}, \text{eff\_tier}, \text{base\_tier}, S_{\text{ret}}, t_{\text{used}}, \text{created\_at\_ms}, \text{id})$ 截断保留 Top `cap`，严格保证逐条流式淘汰与全量批处理淘汰结果 100% 一致。
2. **多槽位自适应相对截断与 6 语常态偏好画像补充（`src/retrieval.rs`、`src/recall.rs`）**：
   - **自适应槽位与截断**：小库（`bank_size < 16`）维持默认 Top 3 与 `0.45` 严格相对截断，确保短对话精准无噪；中大型长程记忆库（`bank_size >= 16` 扩至 `10` 条、`bank_size >= 40` 扩至 `12` 条）自动切换多槽位相对截断与互补词救援（`0.24` / `0.22`，详见第 9.1.5 节），配合二跳残差桥接（第 9.1.4 节）与析取时序对比均衡交错（第 9.1.3 节），解决长跨度多会话人物、多跳与时序聚合题被单条高分记忆截断挤出的瓶颈；
   - **6 语开放式推荐常态偏好画像补充**：当查询命中 6 语开放式推荐/建议意图（如请求推荐餐厅、饮品、礼物、运动、家居布置等）且词面命中的主槽位未满时，自动从当前用户持久饮食禁忌、过敏、健康与生活方式画像记忆中按平滑衰减 `score` 补齐剩余槽位，在不引入向量模型的条件下显著提升跨品类零词面偏好召回率。
3. **统一四层评测体系（`evaluation/`）**：
   - 全仓测试数据集与评测脚本统一归口至 `evaluation/` 四层目录：`modules/`（各模块专项与 395 条确定性门禁）、`e2e_fast/`（44 题双模跨平台共享评测集 `shared_memory_suite_v1`、103 题公测 `dev_fast`、100 轮多 Agent 快速链路）、`e2e_full/`（三大公测集 `PrefEval / LoCoMo / LongMemEval` 全量清单、300 轮多 Agent 并发链路、6 语 600 轮连续对话）与 `anti_overfit/`（零重合未见主题盲测留出清单与 60 条穿透语义负例集），由 `evaluation/runners/` 提供可复现的一键对标能力。

详细接口契约见 [API 文档](AGENT_SESSION_SERVICE_API.md)，全模块及公测集对比实测报告见 [测试报告与标准文档](AGENT_SESSION_SERVICE_TEST.md)。

---

## 12. 配置文件体系与多语言正则策略模块设计（`config/`）

`/config` 目录承载了服务的运行期拓扑配置、维护容量契约以及聚焦「公共 6 类偏好边界裁决 + 私有写侧纯寒暄/单次控设免调 + 滚动笔记事实筛选」的 **6 语极简零误杀正则体系**（v8.2 已彻底清除私有提取后置规则校验与召回/上下文前置 `skip_*` 正则门禁）。通过将高频噪声拦截、安全凭据阻断与公共/私有边界裁决前置到微秒级有界正则引擎，系统在保障安全合规边界的同时免除了 90% 以上日常闲聊与控设指令的无效大模型调用。

### 12.1 `/config` 目录文件拓扑与编译期零 I/O 加载机制

| 配置文件路径 | 所属模块与加载方 | 核心职责与生效机制 |
| :--- | :--- | :--- |
| `config/service.example.toml` | `src/config.rs`（运行期 `--config` 读取） | 守护进程运行期主配置模板：定义 SQLite 路径、UDS Socket 列表与 `[[agents]]`（`agent_id`、`uid`、`public_writer`）、`[model]`（`max_context_tokens`、`prompt_version = "v2"`、`prompt_language` 及 7 类任务输出 Token 上限）、`[recall]`（超时、时区、三路粗召名额）与 `[maintenance]`（`summary_enabled`、`summary_max_bytes`、`dream_enabled`）。 |
| `config/maintenance_policy.toml` | `src/config.rs`（编译内嵌启动校验） | 维护阶段静态容量与单阶段超时契约：固定自动提取正文上限 `memory_text_bytes = 512`、Dream 单页对话上限 `dream_dialogue_bytes = 12288` / `dream_dialogue_messages = 48`、后台单阶段超时 `stage_timeout_ms = 60000` 及笔记压缩目标 `note_target_bytes = 3072`。 |
| `config/policies/common.toml` | `src/shared.rs` & `src/private_policy.rs` | **跨语种公共安全与矩阵基础包**：定义高敏凭据阻断正则、子句切分边界以及 **6×6 跨语种语言名称识别矩阵**。 |
| `config/policies/{zh,en,de,it,fr,es}.toml` | `src/shared.rs` & `src/private_policy.rs` | **生产级 6 语独立策略规则包**（中/英/德/意/法/西各 1 份）：每份文件由 `[public]`（25 项公共记忆双门禁与撤销规则，同时复用于公共媒体召回匹配）和 `[private]`（5 项极简写侧降噪与滚动笔记事实筛选规则）两部分组成。 |
| `config/private_policy.toml` | `src/private_policy.rs::parse`（单测基线） | 单文件紧凑三语（中/英/德）私有门禁回归基线，专用于独立单元测试验证 `PrivatePolicy::parse` 解析器与 `#[serde(deny_unknown_fields)]` 严格字段校验。 |

- **编译期内嵌与惰性 DFA 单例缓存**：`Policy::default_cached()`（`OnceLock`）与 `PrivatePolicy::rules()`（`LazyLock`）在编译期通过 `include_str!` 内嵌 `common.toml` + 6 语 `.toml`，首次访问时使用 Rust 线性时间 `regex`（有限自动机实现，无灾难性回溯风险，且强制校验单条正则非空与长度上限）一次性编译为 `Vec<RulePack>` 常驻内存，运行时零磁盘 I/O、零重复编译。
- **跨语种逻辑或评估**：判定时对 `common` + 6 语规则包执行 `packs.iter().any(...)` 聚合，使中英夹杂（如 `"以后用 English 回复我"`、`"查一下 NAS 的 backup 端口"`）无需依赖前置语种分类即可天然命中。

---

### 12.2 跨语种公共基础包（`config/policies/common.toml`）

1. **`[public].credential_terms` 与 `[private].credential_terms`（全链路高敏凭据一票否决）**：
   - **匹配内容**：6 语密码、口令、私钥、验证码/OTP、PIN 码、API Key、Access Token、Auth Token、Secret Key、Wi-Fi 密码等敏感凭据词汇（如 `密码|口令|私钥|验证码|password|passcode|api.?key|access.?token|passwort|mot de passe|codice pin|contraseña`）。
   - **核心作用与硬件词防误伤设计**：在公共记忆提取（整句含凭据无条件阻断）、私有记忆提取准入、滚动摘要精炼（`Role::User` 含凭据拒绝入摘要）与召回显式意图识别中担任**最高安全红线**，严防任何口令密钥落盘。为避免智能家居高频硬件词 **`"密码锁"`** 被误判为泄露密码，代码层在正则匹配前先将 `"密码锁"` 归一化替换为 `"智能锁"`——因此 `"玄关装了鹿客密码锁"` 作为合法设备事实顺畅放行，而 `"玄关密码锁的密码是 2580"` 仍因第二个 `"密码"` 被精准拦截。
2. **`[public].clause_boundaries` 与 `[public].private_fact_boundaries`（多语子句与转折边界切分）**：
   - **匹配内容**：`clause_boundaries` 匹配全/半角标点及 6 语转折连词（`但是|而是|不过|但|\bbut\b|\bsondern\b|\baber\b|\bmais\b|,\s*\bma\b|\bper[òo]\b|\bpero\b|\bsino\b`）；`private_fact_boundaries` 匹配句末强终结标点（`[。.!！?？;；\n]+`）。
   - **核心作用**：配合 `sentences_with_boundaries` 与引号感知口语话题转折拆分（`split_spoken_topic_pivots`），将无标点 ASR 混句（如 `"以后回复简短点顺便问下明天深圳下雨吗"`）切分为独立语义子句逐句核验，防止后半句的天气问句连坐否决前半句的合法偏好设置。
3. **`[public].locale_zh / locale_en / locale_de / locale_it / locale_fr / locale_es`（6×6 跨语言语种名称核验矩阵）**：
   - **匹配内容**：每项对应一种目标语种在全部 6 种语言下的自然名称（例如 `locale_zh` 同时覆盖 `中文|汉语|普通话|chinese|chinesisch|cinese|chinois|chino|mandarin|mandarino`）。
   - **核心作用**：在 `locale_preference` 后置准入（`Policy::locale_value`）中做交叉验真——无论用户当前用哪国语言下达指令（如用英语说 `"Speak French to me from now on"`），模型提议写入的目标 `locale: "fr"` 都必须在用户 `evidence` 原文中命中 `locale_fr` 正则，彻底阻断小模型凭空篡改系统回复语种。

---

### 12.3 公共记忆 6 类执行偏好双门禁正则体系（`config/policies/*.toml -> [public]`）

每个语种的 `[public]` 节固定包含 **25 项正则**，按职责划分为 **4 大功能层**，核心解决**“如何把面向家庭设备与语音助手的全局执行规则，与用户纯个人生活品味、临时指令、假设提问严格剥离开”**的问题：

| 功能分层 | 正则配置键名 | 主要匹配目标 | 在公共记忆链路中的具体作用 |
| :--- | :--- | :--- | :--- |
| **1. 语境否决与反误杀清洗（3 项）** | `disallowed_context` | 条件假设（`假如/如果/if/falls`）、举例（`比如`）、转述他人/助手建议（`他说/助手建议`）、测试语境与疑问句尾（`吗/呢/?/？`） | 拦截试探性提问、条件假设或他人言论，禁止当作确定性全局规则落库。 |
| | `negated_hypothesis` | 否定假设元规则（`不要替我假设/别擅自假如/don't assume`） | 在 `is_denied` 检测前由 `strip_negated_hypothesis` **先行剥离**（中文同步剥离无疑问词句尾的 `行吗/好吗` 礼貌词），防止用户规定“回复时不要替我假设”因含“假设”二字被 `disallowed_context` 误拦。 |
| | `temporary_context` | 单次权宜限定词（`仅这次/今天先/临时/暂时/改天再说/just this once/temporarily`） | 拦截仅针对当次对话生效的临时调节（如“今天先把音量压到 20”），保护持久默认配置不被污染。 |
| **2. 显式遗忘、防删锁与自然改口（5 项）** | `forget_intent` | 显式删除/忘掉/取消记忆或规则指令（`忘掉/删掉...偏好/取消...默认/不用固定语言/forget/delete/clear`） | 准入显式删除操作；且在公共记忆库为空时触发**空库遗忘快路径拦截**，防止删规则指令回退至私有提取被存成“用户要求忘掉某事”的脏记忆。 |
| | `negated_forget_intent` | 提醒保留/双重否定防删（`不要忘记/千万别删/记住别忘/don't forget/never delete`，中文含负向前缀排除 `别名/特别/分别` 等复合词） | **最高优先级防删锁**：一旦整句命中，`user_allows_delete` 强制为 `false`，冻结一切公共删除与 `autoDream` 冲突删除。 |
| | `retraction_intent` | 口语化习惯放弃、状态停用或取消限令（`不再.../戒了/听腻了/恢复默认/不限了/不叫...了/先问我/no longer/back to default`） | 捕捉不含“删除”字样的自然口语撤销（如“以后不用限着音箱音量了”“客厅那个不叫阳光角了”）。 |
| | `correction_intent` | 纠错改口表达（`更正/纠正/改为/改成/之前说错`） | 标记用户对既有设定的显式更正语义契约。 |
| | `negative_preference` | 媒体负向厌恶与拒推表达（`不喜欢/听腻/看烦/别给我推/避开/少放`） | 辅助识别 `media_preferences` 中的负向黑名单（`*_dislike`）及既有正向喜好的极性反转。 |
| **3. 分品类删除客体锚点（6 项）** | `device_alias_delete_subject`<br>`clarification_delete_subject`<br>`media_delete_subject`<br>`volume_delete_subject`<br>`locale_delete_subject`<br>`reply_delete_subject` | 一一对应 6 类公共记忆的受控业务名词域（别名/映射、澄清/默认执行、音乐/影视/曲风、音量/上限/音箱、语种/语言、回复风格/语气/称呼） | 与 `retraction_intent` 组成 **`retraction_intent ∧ <category>_delete_subject`** 靶向撤销门禁：必须同时具备“放弃/取消语义”和“对应公共品类客体”才放行删除，防止 `"我最近戒糖不喝可乐了"` 误触发公共记忆删除。 |
| **4. 新增/更新双条件 AND 准入门禁（11 项：6 `eligible` + 5 `*_domain`）** | **动作规则（6 项）**：<br>`device_aliases`<br>`clarification_defaults`<br>`media_preferences`<br>`volume_preference`<br>`locale_preference`<br>`reply_preferences`<br>**领域规则（5 项）**：<br>`clarification_domain`<br>`media_domain`<br>`volume_domain`<br>`locale_domain`<br>`reply_domain` | **动作规则**匹配“面向助手/设备的持久规则设定句式”（如 `把X叫做Y`、`一说...就默认...`、`以后多给我推/别放...`、`音量上限不超过...`、`以后统一用...回复`、`回复尽量简短/称呼我...`）；<br>**领域规则**匹配该类别的受控业务实体词表（`device_aliases` 句式自身已强绑定命名结构，无需独立 domain 项）。 | 执行 **`Eligible(cat) ∧ Domain(cat)` 双与门裁决**（同时作用于前置 `eligible_shared_upserts` 按需品类筛选与后置 `admits` 证据核验）：<br>① 0 命中时直接跳过公共提取 LLM 调用；<br>② 精准隔离“个人生活喜好”与“设备执行规则”——如 `"晚饭后我特别喜欢听巴萨诺瓦轻音乐"` 虽命中 `media_domain`，但因缺少要求助手推歌/播控的 `media_preferences` 动作词，Stage 1 直接跳过并交由 Stage 2 沉淀为私有个人画像。 |

---

### 12.4 私有写侧降噪与滚动笔记极简正则体系（`config/policies/*.toml -> [private]`，v8.2 去“正则屎山”重构）

遵循**“宁可降低前置拦截率交由模型兜底，绝不误杀任何日常表达”**的设计铁律，v8.2 彻底移除了召回侧的 `skip_recall`、`skip_context_recall`、`no_recall`、`context_device_command`、`recall_intent`、`dialogue_reference`、`personal_query` 以及提取后置的 `PrivatePolicy::admits` 陈述句校验。每个语种的 `[private]` 节精简收敛为 **5 项高确定性写侧规则**，由 `src/private_policy.rs::PrivatePolicy` 加载：

#### 1) 5 项私有正则匹配目标明细
1. **`noise`**：严格的整句级纯寒暄问候、道谢告别与极短礼貌应答（`你好/早上好/谢谢/好的/晚安/hello/thanks/good morning/hallo/danke`，移除了易误伤个人近况的宽泛情绪词）。
2. **`device_command`**：明确的单次即时智能家居硬件控制与媒体播控指令（`把客厅灯打开/空调调到26度/音量调小一点/暂停播放/turn on/turn off/play/pause`）。
3. **`durable`**：跨会话持久事实保护词——涵盖习惯偏好、过敏忌口、亲属宠物、住址资产、家电耗材保修、医疗日程与状态变更（`平时/习惯/喜欢/过敏/买过/放在/住在/老婆/孩子/猫/型号/滤芯/保修/生日/预约`），用于在“控设 + 事实”混句中豁免持久信息。
4. **`question`**：6 语疑问标点与疑问词（`?/？/多少/什么/哪里/怎么/为什么/who/what/where/why/how`），专供公共滚动笔记过滤纯提问子句。
5. **`entity`**：客观实体属性、空间方位、数字量化与日程地点锚点（`就是/位于/住在/预算/地址/日期/负责人/[0-9]+/周X`），专供公共滚动笔记识别事实密度。

#### 2) 仅保留的两条写侧轻量布尔公式（召回链路 0 前置拦截）
- **链路 A：私有记忆提取写侧免调（`PrivatePolicy::no_information(text)`）**
  仅在 `user` 消息全部子句均为纯寒暄或不含任何持久信号的纯单次控设指令（且同轮无承载事实的长 `assistant` 回复）时跳过 `extract_private`，其余一切日常表达一律放行交由模型裁决：
  $$\text{no\_information}(T) \iff \forall c_i \in T:\; \text{noise}(c_i) \lor \big(\text{device\_command}(c_i) \land \neg\text{durable}(c_i)\big)$$
  （此外，`PrivatePolicy::noise_only(query)` 仅在召回 A/B 分支路由中防止 `"你好"` / `"今天你好吗"` 等纯问候语误触发 B 分支上文回退，绝不拦截当前句自身的正常检索。）
- **链路 B：公共滚动笔记事实句提纯（`PrivatePolicy::note_fact(clause)`）**
  在 `note_refine` 异步整理前预先滤除 `user` 消息中的纯提问句、寒暄与无持久价值的单次控设句：
  $$\text{note\_fact}(c) \iff \neg\text{question}(c) \land \neg\text{noise\_only}(c) \land (\neg\text{device\_command}(c) \lor \text{durable}(c)) \land (\text{entity}(c) \lor \text{durable}(c))$$

---

## A36/A37 统一会话与记忆底座对齐架构（Schema v18，21 接口统一版）

在不退化任何既有 LLM 认知能力（6 语提取/召回/日期泛词/`autoDream`/4 KB 滚动摘要/4096 上下文预算）的前提下，服务演进至 **Schema v21** 并将全部 HTTP over UDS 接口统一收敛至 **21 个正交接口**（原 20 接口精简底座 + 1 个零模型低延迟四源融合视图 `POST /v1/recall/fused`）：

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
  - `DELETE /v1/threads/{thread_id}`（单线程级联删除公共消息、认知对话、绑定轨迹与摘要并**仅精准取消该 `thread_id` 所属排队任务**，绝不推进全局 `owner_state.generation` 误重置该用户其他活跃线程正在 `running` 的任务；保留长期记忆）；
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
- **健康探针与运维配置**：`GET /healthz` 统一承担存活探针，传 `?ready=true` 校验 SQLite 与模型 UDS 连通性（替代原 `/readyz`）；`src/config.rs` 与 `src/main.rs` 支持 `--console-config` 安全展开 `${storage_path}` 及 CLI 参数覆盖；常规查询路由体上限 `96 KiB`，写入与富载荷路由（`/v1/messages`、`/v1/threads`、`/v1/private-entries`、`/v1/memory/public`、`/v1/memory/private`）体上限 `2 MiB`。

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
  - 完善公共/私有 CRUD 契约：后台公共写入自动派生并持久化 `memory_key`，单例类别（`volume_preference`/`locale_preference`）在冲突与容量校验之前先软删旧单例，`ON CONFLICT DO UPDATE` 对派生键类别覆盖陈旧 `memory_key`；墓碑与新建分支补齐活跃键 `409 already_exists` 预检；支持独立游标 `tombstone_cursor`（`deleted_at_ms|category|id`，不传 `include_tombstones_since_ms` 亦可续页）；私有记忆全 CRUD（含 `DELETE`）统一 `128B` ID 上限、NTP 回拨单调时间戳保护、写入与查询自动过滤显式过期行以及 7 天宽限期物理清理；
  - Dream 无变更快路径跳过全表重写与假 `revision_conflict`；`enqueue_due_dreams` 与 `dream::page` 过滤 `manage_memory = 1`、按 `last_dream_at_ms ASC` 公平调度并修复超大首消息 `bytes` 累计与空尾页问题。
- **模型传输、熔断与服务治理健壮性**：
  - `CircuitPermit::drop` 在请求取消/断连时释放 `HalfOpen` 探测位而不误记基础设施故障；超短调用预算（`< 1000ms`）超时不连坐全局前台熔断；`ModelConfig::validate` 与 `Config::validate` 启动前置校验 `token_limits.* < max_context_tokens` 及 `request_timeout_ms >= max(timeout_ms, private_memory_timeout_ms) + 1000`（`api.rs` 自动夹紧调用方超时防 Axum 504）；
  - `fit_wire_messages_to_budget` 支持 `existing_shared` 数组/对象裁剪、覆盖保留最新语义拒收诊断并保护 JSON 语法修复阶段的末轮助手输出；`SseAccumulator` 支持尾部仅含 `usage` 分片与显式 `"error"` 分片报错；`json_recovery` 支持 UTF-8 字符边界安全的忽略大小写 `json`/`JSON` 围栏剥离与 `standard_repair` 优先顺序；`output_normalize` 拒绝将未知 `operation` 静默转为 `"insert"` 且保留缺 `"ids"` 的非空 `select_memory` 对象触发降级；
  - 进程启动接入 `default_lang` 端到端贯穿与周期 `wal_checkpoint_passive()`；优雅关机按 `cancel -> unlink sockets -> 10s drain -> flush_touches` 严格收口；`max_connections` 拒绝增加采样告警日志；
- **策略、提取、日期、笔记与召回质量加固**：
  - 缓存共享只读 `Policy::default_cached()` 消除热路径重复编译；公共与私有凭据检测豁免实体设备词 `密码锁`（仍严拦 `密码锁密码`）；收紧 6 语 `volume_domain` 移除泛化词误伤；收紧中文否定删除正则防跨逗号及 `别名`/`特别`/`别的` 等复合词误杀；放行 6 语礼貌删除问句（含中文 `你...把...删掉吗`）同时在整句级严守条件假设与临时上下文拦截；
  - 公共提取同轮 `(category, id)` 合并保留 `initial_ids`/`reserved_ids` 避免删除后复用旧 ID 或向 SQLite 下发不存在的新建 ID 删除；私有提取以 `update` 命中显式 KV 条目时保留 KV 原样并新增非 KV 事实，对 Prompt 中 KV 预览做 `512B` 封顶；Dream 预算裁剪改用跳过超大条目（`continue`）防饿死后续条目并完善 Salvage 冲突整组回滚；
  - 日期引擎收窄意语 `in_m` 为全拼月份（消除英文 `"a set"` 劫持为 9 月），修复西/意 `"15 ago"` 与德语 `"vor 3 Tagen um 10 Uhr"` 守卫，`infer_future_validity_date` 增加长期状态切换/过敏词保护并在 `clause_around` 支持拉丁句末 `.` 分句；
  - `note_compress` 按 `max_bytes` 动态计算 65% 目标阈值、仅对 `Role::User` 检凭据、允许 `[YYYY-MM-DD]` 前缀、终次尝试在 `call()` 返回 `Error::ModelOutput` 时同样触发兜底淘汰并保留至多 35% 历史摘要前缀；
  - 召回层为 6 语 Snowball `Stemmer` 引入 `thread_local!` 缓存，修复垂直领域全库高词频（`50% < df < 100%`）BM25F 退化，升级拉丁词边界消歧支持变音符号（`Müller`/`Möller`）与后缀重叠词对（`Anna`/`Hanna`），并在高置信度 LLM 检索计划命中时防止无关上一轮覆盖结果；直连降级跳过冗余三路粗召扫描。

### 8. A36/A37 融合架构方案（2026-12-29 版）第四节完整对齐
- **标准 `OpenID + threadId` 与语音设备会话长期记忆默认只读门控**：支持可选请求头 `x-session-source: client | voice | audio | speaker` 与 `x-device-id`（`public_threads.device_id` 列与条件索引 `idx_public_threads_device`）；无屏音箱/语音设备在绑定家庭宿主 `OpenID` 的专属语音会话（`threadType = voice/audio` 或 `x-session-source: voice`）下正常写入多轮上下文与脱敏 `public_refs` 跨模式接力句柄、正常只读召回公共与私有长期记忆（若携带 `x-session-source: voice|audio|speaker` 向已存在的非语音 `default`/`agent` 线程混写 `POST /v1/messages`，服务端直接拒绝并返回 `400 immutable_thread_type`，封堵跨源混写缺口），且强制将语音线程对话标记为 `manage_memory = 0`、零入队 `memory` 提取任务（`autoDream` 亦自动跳过）并拒绝语音来源的 `PUT/DELETE /v1/memory/{public,private}`（`403 Forbidden`）；存储层读写信号量等待超时统一放宽至 `5000ms` 并将 `TouchBuffer::snapshot_barrier` 读锁窄化至微秒级内存快照捕获阶段，消除 AI NAS 磁盘 I/O 抖动下的误 `503`；公共媒体召回同步复用 `Policy::matches_domain` 6 语规则与口语音箱/放歌触发词，且 `PUT /v1/memory/public` 更新已有条目时自动刷新 `create_time` 消除旧时间戳倒挂。
- **客户端会话列表隔离与删会话四层单点级联清理**：`GET /v1/threads` 新增 `excludeVoice=true`（供 Uliya 与已登录 HDMI 客户端纯净拉取客户端会话列表，不混入音箱日常控设语音流）与 `deviceId` 过滤；`DELETE /v1/threads/{thread_id}` 在同一写事务内原子清理 `public_threads`、`public_thread_messages`、`summaries`、`turns`/`private_messages`/`public_messages`、跨 Agent 绑定该线程的 `agent_private_entries` 私有轨迹并取消该线程在途 `jobs`，同时写入 `thread_deletions` 增量墓碑供网关与客户端级联同步。

### 7. 上线前终审 P0-1 ~ P0-6 精准止血加固（2026-12-24）
- **P0-1 超长 `.md`/显式记忆全链路保护**：`select_memory` 通过 `retrieval::query_centered_preview` 对 `> 512B` 记忆构建查询居中预览（选中后返回完整正文），`extract_private`/`dream` 对全部超长记忆（含非 KV）统一 512B 封顶；`trim_json_payload_once` 优先截断超长候选文本并禁止 `force_shrink_wire_messages` 将 `select_memory`/`dream_consolidate` 缩成空集；BM25F 引入 128-token 截尾均值 `winsorized_average_length`、排除无触发词超长文档对 `avg_triggers` 的拉低，并对 `> 512B` 长文档夹紧长度比 `<= 3.5`（常规短记忆零漂移）。
- **P0-2 消除超时截止倒挂**：当底层为托管熔断器的 `QwenModel` 时，`recall.rs`、`memory_stages/mod.rs`（`+250ms`）与 `lifecycle.rs`（`+500ms`）为外层超时保护预留安全余量，确保 `QwenModel::complete` 内层超时先触发并准确结算 `foreground`/`background` 熔断器。
- **P0-3 公共清空分域隔离与 `master-agent` 私有保活**：`DELETE /v1/memory/public?all=true` 新增可选 `scope_type`（`user` / `home` / `all`，向下兼容省略时为 `all`），清空公共记忆不再取消 `master-agent` 的待提取 `memory` 任务；`lifecycle::process` 通过 `store.shared_barriers()` 在 Stage 1 按 `user`/`home` 屏障精准跳过已撤销公共类别并无缝放行 Stage 2 私有提取。
- **P0-4 重启租约回收与 NTP 回拨防护**：`Store::open_with_public_agent` 启动时回收遗留 `state = 'running'` 任务并夹紧超前 `next_at_ms`；`autoDream` 间隔判断容忍 `last_dream_at_ms > now` 时钟回拨；`queries::recent_before` 与 `public_recent` 改为按单调自增 `seq`/`last_seq DESC` 排序。
- **P0-5 公共误删收口（保留残缺 `update -> delete` 兜底）**：限定 `items.len() == 1` 单例删除兜底仅作用于单例类别（`volume_preference`/`locale_preference`/`media_preferences`）；当 `forgets` 强转检测到候选携带不同于旧值的非空新值时保留 `Update`/`Insert`（不误转删除），同时完整保留原残缺 `update` 自动降级 `delete` 兜底逻辑。
- **P0-6 `autoDream` 防跳过对话与 Salvage 防复活**：`store/dream.rs` 过滤 `role != 'tool'` 防止大工具返回撑爆分页；`cap_dialogue_by_token_budget` 改为按 450-token 正向分页并仅推进游标至实际送审的 `effective_end_seq`（`store/dream.rs::commit` 放行严格前推子页游标触发续页），空对话中间页跳过无效 LLM 调用；Salvage 模式遇 `bad_merge` 或源索引与 `deleted`/`touched` 重叠时整条跳过，杜绝已删记忆借合并复活。

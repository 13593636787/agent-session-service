# agent-session-service Langfuse 可观测与评测看板使用指南

本文档面向研发、测试、算法及运维团队，系统说明 `agent-session-service` 接入 Langfuse 后的界面结构、数据模型、全量指标释义、核心场景排查路径及 Bad-Case 闭环流程，确保跨团队成员无需前置经验即可独立完成链路分析、版本回归与线上问题定位。

- **项目看板地址**：https://langfuse.ugreencloud.com/project/cmxocxbcr00mbmo074cgsu4ap
- **适用界面版本**：Langfuse `v3.225.4 OSS`（文中提及的菜单、页签与按钮名称均与当前部署界面保持一致）

---

## 一、数据模型与核心概念

Langfuse 平台提供统一的数据采集与可视化容器，看板中展示的全部链路节点、标签、评分指标及扩展字段，均由本服务的 Rust 服务端代码（`src/api.rs`、`src/recall.rs`、`src/lifecycle.rs`、`src/memory_stages/dream.rs`、`src/notes.rs`、`src/model.rs`、`src/langfuse.rs`）与评测工具链（`scripts/langfuse_eval.py`、`scripts/langfuse_badcase.py`）结构化上报。

| 概念 | 定义与职责 | 在 `agent-session-service` 中的具体映射 |
| :--- | :--- | :--- |
| **Trace（链路）** | 单次外部接口请求的完整生命周期记录 | 每次调用 UDS HTTP 接口（如 `api.messages.write`、`api.memory.private.recall`）生成 1 条 Trace |
| **Span（步骤）** | 链路内部的单个程序执行阶段 | 如前置过滤 `prefilter.private`、粗召候选 `retrieval.candidates`、降级排序 `fallback.bm25_decay` |
| **Generation（模型推理）** | 粉色图标标识，专指单次大语言模型调用 | 如 `llm.extract_private_memory`、`llm.select_memory`、`llm.search_plan`（自动携带 Prompt 版本与 Token 用量） |
| **Session（会话）** | 将同一多轮对话产生的多条 Trace 按时间轴聚合 | 服务端默认以 `{owner_id}:{home_id}:{thread_id}` 生成 Session ID，串联写入、召回与异步 Dream 整理 |
| **Input（输入）** | 当前节点的业务主输入载荷 | 如用户问句 `query`、待提取原话、完整模型请求消息列表 |
| **Output（输出）** | 当前节点的业务主输出载荷 | 如召回的 `memories`、提取准入状态、模型原始输出 JSON、降级边界追踪结果 |
| **Metadata（元数据）** | 描述本次执行维度、运行参数与路由状态的结构化扩展字典 | 与业务正文解耦，记录 `lang`、`module`、`branch`、`b_triggers`、`cur_filler_hits` 等上下文维度，用于条件筛选与多维分析 |
| **Tags（标签）** | 挂载在 Trace 上的扁平字符串集合 | 用于列表页快速检索与归类（如 `badcase`、`lang:zh-Hans`、`agent:uclaw`、`run:<批次名>`） |
| **Scores（指标评分）** | 可聚合统计、绘制趋势曲线与执行回归对比的量化数值 | 如 `health_ok (1/0)`、`degraded (1/0)`、`eval_pass (1/0)`、`latency_ms`、`retry_count` |

> **`Input / Output` 与 `Metadata` 的职责边界**：
> - `Input` 与 `Output` 记录业务数据的输入与计算结果；
> - `Metadata` 记录执行环境、算法配置与分支属性，不侵入业务载荷。例如在 `Datasets` 中，`Input` 为测试输入、`Expected Output` 为期望结果，而 `Metadata` 记录 `{lang: "es", module: "m1_public", op: "skip", case_id: "pub22"}`，用于按语种、模块和操作类型做细粒度归类。

---

## 二、界面模块全景导览

左侧导航栏共分为四大功能域，日常观测、评测与运维主要依托以下模块。

### 2.1 `Dashboards`（全局监控大盘）

进入 `Dashboards` 可查看 4 个内置标准看板（亦可通过右上角 `+ New dashboard` 自定义业务图表）：

| 看板名称 | 核心监测内容 | 指标分析要点 |
| :--- | :--- | :--- |
| **`Langfuse Home`** | 项目总览：Trace 总量、各模型调用次数、Token 总消耗、整体延迟及核心 `Scores` 均值趋势 | 每日巡检首选入口。重点关注 `health_ok` 是否偏离 `1.0`、`degraded`（降级率）与 `retry_count` 是否出现异常抬升 |
| **`Langfuse Latency Dashboard`** | 性能耗时监控：按接口（Trace）与模型任务（Generation）统计 P50 / P90 / P95 / P99 耗时 | **端侧 NAS 4B 模型核心性能看板**。重点监控 `llm.select_memory` 的 P95 是否逼近 **`4000ms`** 超时预算、`llm.search_plan` 的 P95 是否逼近 **`3000ms`** 超时预算，以评估端侧算力余量与降级风险 |
| **`Langfuse Usage Management`** | 资源与用量监控：各任务的 Prompt Input / Completion Output Token 分布及事件吞吐量 | **用于监测上下文预算是否膨胀**。经 Top 40 按需筛选后，私有提取输入应稳定在 ~3,000 Token 区间；若某任务输入 Token 异常翻倍，需排查候选截断或筛选逻辑 |
| **`Langfuse Cost Dashboard`** | 模型费用统计：按模型维度汇总 API 成本（USD） | 运行本地 NAS Qwen3.5-4B 时未配置计费单价，默认显示 `$0`；切换云端商用模型（如 DeepSeek API）压测时，用于核算单次调用与批次评测成本 |

### 2.2 `Observability`（链路可观测与会话追踪）

- **`Tracing`**：单次请求追踪列表，支持按时间区间、Environment、`Trace Name`、`Tags`、`Scores` 组合过滤；点击单条记录可查看完整调用树与各节点详情。
  - *注：页面右上角时间窗默认为 `Past 1 day`，回溯历史数据时需手动调整为 `Past 7 days` 或 `Past 30 days`。*
- **`Sessions`**：按会话维度聚合全部关联 Trace，按时间顺序展示从首轮写入、异步提取、多轮隐式指代召回到后台 Dream 整理的完整演进过程，适用于跨轮次上下文与记忆一致性分析。
- **`Users`**：按脱敏哈希身份（`usr:<sha256>`）汇总单用户请求频次与耗时特征。

### 2.3 `Prompt Management`（系统提示词版本管理）

- **`Prompts`**：统一托管全部 **14 套系统提示词**（7 类模型任务 × `zh`/`en`，命名规范为 `agent-session/{task}/{zh|en}`，例如 `agent-session/extract_private_memory/zh`）。
  - **版本标签规范**：
    - **`production`**：服务端开启 `[langfuse].prompt_management_enabled = true` 时线上拉取的生效版本；
    - **`v1-archived`**：完整封存的 V1 历史基线版本；
    - **`v2` / `latest`**：当前 V2 迭代版本。
  - **常用操作说明**：
    - **线上版本切换与回滚**：在左侧版本列表选中目标历史版本，点击版本标签栏的编辑图标调整 `production` 标签指向即可（服务端本地内存缓存默认 TTL 300s，过期后自动生效，无需重启进程）；拉取远端 Prompt 全程（含响应体读取）受 1500ms 超时约束，遇 404 或网络超时自动写入 **30s 负缓存**（`PromptCacheEntry::Negative`，避免重复卡顿且并发锁内保护已有有效 `Hit` 不被滞后失败覆盖）；
    - **版本指标分析（`Metrics` 页签）**：位于页面顶部 `Versions` 右侧，按版本号横向对比调用量、平均耗时、Token 消耗与关联评分；
    - **调用溯源（`Linked Generations` 页签）**：位于详情区中部，列出所有命中当前 Prompt 版本的模型推理记录；
    - **版本精确 Diff**：建议使用配套 CLI 输出标准 unified diff：
      ```bash
      python3 scripts/langfuse_prompts.py diff --task extract_private_memory --lang zh
      ```
- **`Playground`**：用于在线临时调试 Prompt 文本与模型输出，不直接影响线上生产标签。

### 2.4 `Evaluation`（评测体系与质量分析）

`Evaluation` 下的 4 个子模块构成完整的自动化评测与人工复核体系：

| 模块 | 职责定位 | 使用方式与分析说明 |
| :--- | :--- | :--- |
| **`Datasets`** | **标准评测集与版本回归对比中心** | 托管 10 套 6 语全模块评测集（`prefilter`、`m1`~`m6`、`retry-stress`、`e2e-100`、`badcases`）。进入任意数据集后：<br>• **`Items` 页签**：查看标准测试用例的 `Input`、`Expected Output` 与 `Metadata`；<br>• **`Experiments` 页签**（对应版本批次列表）：查看历次实验运行的平均 `eval_pass`（通过率）与延迟统计；**勾选两个批次点击 `Compare`**，可逐题并排对比通过/退化差异，并直接点击关联 Trace 链接进入根因排查 |
| **`Scores`** | **全量量化指标台账与统计分析** | 汇集服务端自动上报指标（`health_ok`、`degraded`、`latency_ms` 等）及评测脚本上报得分（`eval_pass`、`eval_latency_ms`）。<br>• **趋势与分布分析**：点击左上角 `Scores` 右侧的 **`Analytics` 页签**，选定目标指标即可查看均值、分布直方图、时间趋势曲线及双指标相关性；<br>• **异常明细检索**：在 `Scores` 列表页点击表格左上角过滤图标，按 `Name = eval_pass` 且 `Value = 0`（或 `degraded = 1`）筛选，通过最左列 Trace ID 直接跳转对应链路 |
| **`Evaluators`** | **自动化模型评审器（LLM-as-a-Judge）** | 支持配置外部裁判模型对线上采样流量执行自动化质量打分；当前项目采用确定性规则与基准数据集评测，暂未启用在线裁判 |
| **`Human Annotation`** | **人工标注与复核队列** | 用于管理待人工审核的线上疑难样本，支持测试/研发人员在页面完成人工判标与根因批注 |

> *环境字段说明*：`Scores` 列表中同一条评测链路可能同时呈现 `Environment: eval` 与 `Environment: default`，前者来自服务端进程上报（取自 `[langfuse].environment`），后者来自离线评测脚本补充写入的评分记录，属预期行为，分析时按 `Name` 与 `Value` 聚合即可。

---

## 三、全量埋点与字段字典

### 3.1 Trace 名称字典（接口入口）

| Trace Name | 对应接口 | 业务职责 |
| :--- | :--- | :--- |
| `api.messages.write` | `POST /v1/messages` | 写入对话消息；写入 `user` 时异步挂载记忆提取任务，写入 `public_writer` 的 `assistant` 时异步挂载滚动笔记精炼任务 |
| `api.memory.private.recall` | `POST /v1/memory/private/recall` | 私有长期记忆召回（前置跳过、3 路粗召、LLM 选型或尺度无关乘法降级） |
| `api.memory.public.recall` | `POST /v1/memory/public/recall` | 公共 6 类设备/助手执行偏好确定性召回（无 LLM 调用） |
| `api.context.private.search` | `POST /v1/context/private/search` | 私有历史上下文检索（6 语日期与关键词规划或 FTS5+BM25 降级） |
| `api.context.public` | `POST /v1/context/public` | 获取公共 4 KB 滚动摘要与最近 2 轮公开对话 |
| `api.context.private.recent` | `POST /v1/context/private/recent` | 获取当前 Agent 最近 N 轮完整私有对话 |
| `api.memory.private.state` / `public.state` | `POST /v1/memory/*/state` | 查询当前分区的存量私有 / 公共记忆快照 |
| `api.memory.clear` / `api.threads.delete` | `POST /v1/memory/clear` 等 | 清空记忆并推进屏障 / 删除指定线程对话 |

### 3.2 Span 与 Generation 节点字典（内部执行树）

| 节点名称 | 类型 | 职责与核心排查关注点 |
| :--- | :---: | :--- |
| `prefilter.public` / `prefilter.private` | Span | 写入前置噪声过滤；关注 `output.decision` 为 `pass`（放行）或 `intercept`（拦截） |
| `prefilter.recall_skip` / `prefilter.context_skip` | Span | 召回前置短路过滤；纯寒暄或纯设备开关指令直接返回空集，避免无效 LLM 开销 |
| `maintenance.public_memory` / `private_memory` / `notes` / `dream` | Span | 后台异步 Worker 执行周期包裹；关注 `elapsed_ms`、`status` 与 `error` |
| `extraction.public_memory` / `extraction.private_memory` | Span | 公共/私有记忆提取与入库准入；关注 `context_total -> context_sent`、`attempts`、`rejection_codes` |
| `recall.public_memory` | Span | 公共记忆召回明细；关注 `media_matched`、`matched_media_terms` 与各类别返回条数 |
| `retrieval.candidates` | Span | 私有记忆三路粗召候选池；关注 `filler_clean`、三路条数分布及 `small_bank_short_circuit` |
| `fallback.bm25_decay` | Span | 私有记忆降级排序；关注 `branch`、`filler_clean` 及完整 `gating_boundary` 边界判定参数 |
| `context.fts5_search` | Span | 私有上下文模型路径 SQLite FTS5 检索；关注 `retrieval_method`（`model` / `model_fts5_supplement` / `model_date_window_relax`） |
| `fallback.fts5_bm25` | Span | 私有上下文降级检索；关注 `filler_clean` 与 `gating_boundary`（上文实体补全、严格过滤、纯实体重查、窄窗放宽、纯代词限轮） |
| `dream.apply` | Span | autoDream 整理与提交；关注活跃数、送审数、过滤后有效对话数、合并/删除与抢救状态 |
| `notes.compress` / `notes.refine` | Span | 公共滚动笔记 ≥ 4 KB 压缩与单轮精炼追加 |
| `llm.<task>`（粉色图标） | Generation | 实际模型推理调用（如 `llm.extract_private_memory`、`llm.select_memory`、`llm.search_plan`），含 Prompt 名称/版本、Token 统计、`queue_ms`、`io_ms`、`retry_round`，以及 4096 上下文预算与瞬断重试字段（`max_context_tokens`、`estimated_input_tokens`、`effective_max_tokens`、`proactive_trimmed`、`overflow_trim_retries`、`transient_http_retries`） |
| `llm.circuit_open.<task>` | Event | 熔断器打开事件（按 `circuit_pool = foreground / background` 分片隔离，连续 3 次超时/不可用触发，10ms 内跳过模型直走降级） |

### 3.3 典型 `Output` JSON 字段释义

#### 1) 对话写入与异步维护链路
- **`api.messages.write`**：
  ```json
  {"completed": true, "duplicate": false, "memory_extracted": false, "message_seq": 34}
  ```
  - `completed`：当前 `turn_id` 轮次是否闭环（写入 `user` 为 `false`，写入 `assistant` 为 `true`）；
  - `duplicate`：是否触发 `message_id` 幂等去重；
  - `memory_extracted`：同步落盘返回时通常为 `false`（记忆提取由后台异步 Worker 完成）；
  - `message_seq`：该消息在存储中的全局单调序号。
- **`prefilter.*`**：`{"decision": "pass"}`（放行进入提取）或 `{"decision": "intercept"}`（判定无记忆价值已拦截）。
- **`extraction.private_memory` / `extraction.public_memory`**：
  ```json
  {"attempts": 1, "deleted_private": 0, "private_updated": true, "rejection_codes": [], "shared_updates": 0, "status": "admitted"}
  ```
  - `attempts`：模型调用次数（`1` 为首次即成功，`> 1` 表示触发了结构化反馈重试）；
  - `status`：`"admitted"`（校验通过并提交）/ `"noop"`（模型判断无需变更）/ `"rejected"`（校验拒收，具体原因见 `rejection_codes`）；
  - `context_total` / `context_sent`：分区存量活跃条目总数 → 按需筛选后实际输入模型的条目数。
- **`maintenance.*`**：`{"elapsed_ms": 6219, "error": null, "status": "ok"}`（后台维护任务总耗时与执行结果）。

#### 2) 私有记忆召回链路
- **前置短路返回**：`{"degraded": false, "elapsed_ms": 1, "memories": [], "retrieval_required": false}`（命中 `skip_recall`，未调用模型）。
- **`retrieval.candidates`（三路粗召候选池）**：
  - `total_entries` / `active_entries`：全库条目数 / 剔除已过期 `validity_date` 后的活跃条目数；
  - `bm25_channel_count` / `context_channel_count` / `score_channel_count`：当前句 BM25F（上限 12）、近 1–2 轮上下文 BM25F（上限 4）、平滑衰减 Score（上限 3）三路各自贡献的候选条数；
  - `small_bank_short_circuit`：`true` 表示活跃记忆 `<= 19` 条，已完整保留全部活跃条目送入模型；
  - `bypassed_for_fallback`（位于 `metadata`）：当 `timeout_ms = 0` 或熔断打开走直连降级时为 `true`，表示跳过冗余三路粗召扫描、直接复用降级链路的 `filler_clean` 结果以降低延迟，同时保持 `retrieval.candidates` 节点结构完整；
  - `filler_clean`：`cur_matched_fillers`（命中的 6 语口语追问虚词列表）、`cur_filler_hits`（命中个数）、`cur_emptied`（清洗后是否归零，为 `true` 表示纯指代追问）。
- **`fallback.bm25_decay`（私有记忆降级边界追踪）**：
  - `branch`：实际进入的降级分支——`"current_primary"`（分支 A 当前句主通道）/ `"context_fallback"`（分支 B 折权上文兜底通道）/ `"empty"`（无有效命中）；
  - `recalled_count` / `recalled_ids`：最终召回条数与记忆 ID 列表；
  - `disambiguated_dropped`：冲突消歧 `disambiguate` 剔除的条目数；
  - `touch_reinforce_score`：降级路径恒为 `false`，用于验证降级仅递增审计 `recall_count` 而不刷新热度；
  - `gating_boundary`（全量边界判定依据）：
    - `bank_size` / `idf_max`：活跃记忆库规模 $N$ 及理论最高 $\text{IDF}_{\max}(N)$；
    - `max_cur_norm` / `norm_cur_floor (0.18)`：当前句最高尺度无关归一化分与 **分支 A 准入门槛**（单正文稀有词 ≈ `0.846`、单触发词稀有词 ≈ `0.600`、全库高频泛词 `< 0.15`，`0.18` 用于拦截高频泛词碰瓷并保住有效单触发词查询留在 A 分支）；
    - `max_ctx_norm` / `norm_ctx_floor (0.22)`：上文最高尺度无关归一化分与 **分支 B 上文准入门槛**（因近 1–2 轮口语上文较长、噪声更多，故较 A 分支 `0.18` 更严，仅放行确与上文强相关的候选）；
    - `metadata` 中的 BM25F 字段参数：`w_text (0.75)`、`w_triggers (0.45)`（等效词频倍率，非概率分配无需和为 1）、`b_text (0.75)`（正文强长度惩罚）、`b_triggers (0.25)`（触发词轻长度惩罚，避免重罚 6–8 词富触发词条目）；
    - `best_cur_matched_terms` / `best_cur_only_single_cjk_bigram` / `cur_clean_token_count` / `single_bigram_override`：弱单中文 bigram 碰瓷保护的判定输入与最终覆盖标记；
    - `relative_cutoff_ratio`（`0.45` 或 `0.55`）/ `top_hybrid_score` / `effective_cutoff_score` / `pre_cutoff_count` / `post_cutoff_count` / `dropped_by_relative_cutoff`：相对截断阈值及截断前后条目数；
    - `top_candidates`：前 5 名候选的逐项评分明细（`id`、`cur_raw`、`cur_norm`、`ctx_raw`、`ctx_norm`、`hotness_u`、`hybrid_score`、`matched_cur_terms`、`matched_ctx_terms`、`kept`）。

#### 3) 私有上下文降级链路（`fallback.fts5_bm25`）
- `date_term` / `keywords`：6 语日期解析器提取的历史日期泛词与最终检索词；
- `filler_clean`：`cur_matched_fillers`（当前问句剥离的虚词）与 `ctx_matched_fillers`（上文用户轮剥离的虚词）；
- `gating_boundary`：
  - `cur_entities` / `cur_attrs` / `ctx_entities`：当前句实体词、配置属性词以及从近 2 轮提取的上文实体词；
  - `used_context_terms` / `context_turns_scanned`：是否触发隐式指代上文实体补全及扫描轮数；
  - `strict_filter_applied` / `strict_filter_before` / `strict_filter_after`：`filter_supplement_turns` 跨实体严格过滤前后轮次数；
  - `entity_only_retry_triggered`：带属性检索为空时是否触发“仅上文实体重查”；
  - `narrow_date_relax_triggered`：窄日期窗口（≤ 14 天）无词面命中时是否触发纯日期窗口兜底；
  - `pure_pronoun_turn_cap_applied`：纯代词无属性无日期查询是否将返回上限收紧至 `min(max_turns, 3)`。

### 3.4 `Tags` 标签字典

| Tag 模式 | 含义 | 典型检索用途 |
| :--- | :--- | :--- |
| `badcase` | 接口异常、非预期降级或维护失败时自动标注 | 线上巡检与异常集中排查 |
| `badcase:<code/reason>` | 细粒度故障原因（如 `badcase:deadline_exceeded`、`badcase:model_circuit_open`） | 区分超时、熔断与业务校验失败 |
| `run:<run_name>` | 实验批次标识（如 `run:v2-4b-scale-free-recall-20261216`） | 隔离单次评测批次数据 |
| `lang:<lang>` | 语种标识（`zh-Hans` / `en` / `de` / `it` / `fr` / `es`） | 按语种专项排查质量问题 |
| `agent:<agent_id>` | 调用方 Agent（`master-agent` / `ha_agent` / `uclaw`） | 按业务角色区分公共与私有链路 |
| `module:<module>` | 功能模块标识（`private_recall` / `public_memory` / `m3_private_recall` 等） | 按模块筛选 Span 与 Trace |

### 3.5 `Scores` 指标字典与健康基线

| 指标名 | 取值范围 | 健康基线 | 异常判读标准 |
| :--- | :---: | :---: | :--- |
| `health_ok` | `0` 或 `1` | **`1`** | `0` 表示接口执行异常或后台任务重试耗尽失败 |
| `degraded` | `0` 或 `1` | **`0`** | `1` 表示走降级路径（需结合 `reason != model_bypassed` 排除主动压测直绕） |
| `circuit_open` | `0` 或 `1` | **`0`** | `1` 表示召回链路连续 3 次超时/不可用触发熔断 |
| `retry_count` | 整数 `0..2` | **`0`** | `> 0` 表示模型首次输出存在语法或校验异常并触发了结构化升温重试 |
| `salvaged` | `0` 或 `1` | **`0`** | `1` 表示 Dream 终次尝试执行了局部合法项抢救 |
| `job_canceled` | `0` 或 `1` | **`0`** | `1` 表示任务重试耗尽被确定性取消或跳过（Dream 遇临时基础设施故障按 60s 退避保游标重排及 `CircuitOpen` 延后不误记此项） |
| `latency_ms` / `eval_latency_ms` | 毫秒 | 越低越好 | 同步写接口应 `< 10ms`；私有记忆模型召回 `< 4000ms`；降级路径 `< 10ms` |
| `eval_pass` | `0` 或 `1` | **`1`** | 评测集单项通过判定（批次均值即模块通过率） |
| `badcase_fixed` | `0` 或 `1` | **`1`** | Bad-Case 本地回放复现验证通过后自动回写的修复标记 |

---

## 四、核心场景标准排查流程

> **Trace 详情页界面操作要点**：
> - 右侧详情区提供 3 个页签：**`Preview`**（查看选中节点的 `Input` / `Output` / `Metadata`）、**`Log View`**（整条链路扁平日志流）、**`Scores`**（查看挂载在当前 Trace 或节点上的全量量化打分，拖动底部横向滚动条可查看 `Value` 与失败 `Comment`）；
> - 详情页顶部工具栏的 **`▶`（Play trace over time）** 仅用于按历史真实时间戳动画回放各节点执行顺序与耗时瓶颈，**不会重新触发接口请求或模型调用**。

### 场景 1：私有记忆未召回、误召回或触发降级
1. 在 **`Tracing`** 按 `Trace Name = api.memory.private.recall` 定位请求（或在 **`Datasets → m3-private-recall-6lang → Experiments`** 点击失败行关联 Trace）；
2. 查看根节点 **`Preview → Output`**：确认 `degraded`、`retrieval_method` 及 `reason`；
3. 点选 **`retrieval.candidates`**：
   - 检查 `active_entries` 确认目标记忆是否已真实入库且未过期（若库中缺失，根因在上游写入阶段 `api.messages.write`）；
   - 检查 `filler_clean` 与三路通道计数，确认目标记忆是否进入候选集；
4. 按实际路径进一步下钻：
   - **模型路径**：点选 **`llm.select_memory`**，核对 `Input` 中的 `candidates` 列表、近 3 轮对话及模型 `Output` 的选中 ID；
   - **降级路径**：点选 **`fallback.bm25_decay`**，检查 `output.branch`、`gating_boundary` 中的归一化分与门槛对比、`single_bigram_override` 标记以及 `top_candidates` 逐条打分与截断结果。

### 场景 2：私有上下文检索未命中历史轮次
1. 打开对应的 `api.context.private.search` Trace；
2. **模型路径**：先检查 **`llm.search_plan`** 输出的 `date_term` 与 `keywords` 是否准确，再检查 **`context.fts5_search`** 的 `turns_found` 与 `retrieval_method`；
3. **降级路径**：点选 **`fallback.fts5_bm25`**，依次核对 `input.stripped_query`（日期剥离结果）、`output.filler_clean`（虚词剥离清单）以及 `output.gating_boundary`（是否成功借用上文 `ctx_entities`、`strict_filter_before -> after` 是否误滤目标轮次、以及各类兜底重查标记）。

### 场景 3：用户发言未写入记忆或提取结果偏差
1. 通过 **`Sessions`** 定位目标会话，展开对应轮次的 `api.messages.write` Trace；
2. 展开后台子任务 `maintenance.public_memory` 或 `maintenance.private_memory`；
3. 先检查 **`prefilter.*`**：若 `decision == "intercept"`，说明被前置规则拦截，需核对 `config/policies/*.toml` 或 `src/shared.rs` / `src/private_policy.rs`；
4. 若 `decision == "pass"`，依次查看 **`extraction.*`**（核对 `context_total -> context_sent`、`attempts`、`rejection_codes`）及 **`llm.extract_*`**（核对模型原始输出 JSON 与 Prompt 版本）。

### 场景 4：版本发布前的回归对比验收
1. 执行批量评测实验：
   ```bash
   python3 scripts/langfuse_eval.py run-experiment \
     --suite modules --langs all --model-backend local \
     --prompt-management --run-name v2-4b-release-check
   ```
2. 在看板进入 **`Evaluation → Datasets`** → 选择对应数据集 → 切换至 **`Experiments`** 页签 → 勾选基线批次与候选批次并点击 **`Compare`**，逐项复核变更差异；
3. 在 CI 或发布前执行自动化零退化门禁校验（存在任意退化项时返回非零退出码）：
   ```bash
   python3 scripts/langfuse_eval.py compare-runs \
     --dataset agent-session/m3-private-recall-6lang \
     --base-run v2-4b-live-baseline-20261215 \
     --candidate-run v2-4b-release-check \
     --fail-on-regression
   ```

---

## 五、Bad-Case 回流与回归沉淀机制

### 5.1 设计原则：为什么 `agent-session/badcases` 默认为 0 条

为保障回归测试集的信噪比与长期可维护性，本服务将 **“线上自动发现”** 与 **“沉淀入回归集”** 拆分为两个独立阶段：
1. **自动发现（实时打标）**：当发生接口报错、非预期降级、熔断或任务失败时，服务端自动为 Trace 附加 `badcase` 及 `badcase:<原因>` 标签（可在 `Tracing` 中直接按 `Tags: badcase` 检索）；
2. **审核沉淀（人工准入）**：原始异常中可能混杂瞬时网络抖动、重复样本或缺乏明确标准答案的请求，因此不会全自动写入 `agent-session/badcases` Dataset；仅当研发/测试完成根因确认并补齐期望输出后，才执行 `promote` 归档入库。在尚未执行首次沉淀前，该测试集保持 `0` 条属于正常初始状态。

### 5.2 标准沉淀方式

- **方式一：工程化脚本 3 步闭环（推荐，自动脱敏并纳入 Git 版本管理）**
  ```bash
  # 1. 拉取最近 72 小时带 badcase 标签的 Trace 至本地收件箱（二次凭据脱敏）
  python3 scripts/langfuse_badcase.py pull --tag badcase --from-hours 72

  # 2. 基于捕获的原始模型输出执行确定性回放复现，修复验证通过后自动回写 badcase_fixed=1
  python3 scripts/langfuse_badcase.py reproduce \
    --file evaluation/badcases/inbox/<trace_id>.json \
    --mode replay-mock

  # 3. 确认沉淀：归档至 evaluation/badcases/confirmed/ 并附 sourceTraceId 写入 Langfuse Dataset
  python3 scripts/langfuse_badcase.py promote \
    --file evaluation/badcases/inbox/<trace_id>.json \
    --case-id bc-001 \
    --root-cause "根因说明"
  ```
- **方式二：看板页面直接入库**
  - 在 `Tracing` 详情页点击右上角 **`+ Add to datasets`** → 选择目标数据集 **`agent-session/badcases`** → 填写标准 `Expected Output` 后保存，系统自动保留与原始 Trace 的溯源关联。

---

## 六、部署配置建议与常用运维命令

### 6.1 NAS 生产部署开关策略
- `config/service.toml` 中 **`[langfuse].enabled` 默认为 `false`**：关闭状态下不初始化 HTTP 客户端、不拉取远端 Prompt、产生零外网流量与零额外资源开销，适用于默认离线部署的 NAS 环境；
- 在灰度或测试 NAS 开启 `enabled = true` 时：全链路采用**异步有界队列（`queue_capacity = 2048`）+ Fail-Open（故障开放）** 策略，网络中断或 Langfuse 不可达绝不阻塞前台 UDS 接口与后台维护 Worker；后台导出器支持 HTTP `207 Multi-Status` 部分写入错误明细告警，并在优雅关机时并发收齐全部 `Flush`/`Shutdown` 确认信号防遗漏；认证密钥严格通过环境变量 `LANGFUSE_PUBLIC_KEY` / `LANGFUSE_SECRET_KEY` 注入，严禁明文写入配置文件，且全部上报载荷均经支持自定义策略注入的凭据正则脱敏器处理（替换为 `[REDACTED_CREDENTIAL]`）。

### 6.2 常用工具命令速查
```bash
# 提示词管理：全量同步 / 本地与线上 Diff / 紧急回滚至 V1 归档版
python3 scripts/langfuse_prompts.py push --version both
python3 scripts/langfuse_prompts.py diff --task extract_public_memory --lang zh
python3 scripts/langfuse_prompts.py rollback --task all --lang all --to-label v1-archived

# 评测集管理：同步 10 套评测集 / 批跑指定模块 / 双批次回归门禁对比
python3 scripts/langfuse_eval.py sync-datasets
python3 scripts/langfuse_eval.py run-experiment --suite m3 --langs all --model-backend local --prompt-management --run-name <run_name>
python3 scripts/langfuse_eval.py compare-runs --dataset agent-session/m3-private-recall-6lang --base-run <base> --candidate-run <cand> --fail-on-regression
```

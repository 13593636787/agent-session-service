# A36/A37 HA 与 UClaw 联合方案 — Design

**团队开发基线 v7.4（2026-11-24 真机验证校准）** · 产品规格与待决项见 [Spec](SPEC.md) · 模块级详细设计见 [分块详细设计索引](detailed/README.md) · 路由评测契约见 [模块 6](detailed/06-master-router-eval-and-contract.md) · 4 周开发测试排期见 [里程碑计划](MILESTONE_PLAN.md)

## 1. 设计概述：控制编排与数据底座正交解耦

### 1.1 两条清晰分离的设计主线

本方案将多 Agent 协同拆解为两个职责正交的平面，使各 Agent 内部改造与相互影响最小化：

1. **控制与协作面（Master + Sub-Agent，纯协议交互）：**
   对照行业主流的 Hierarchical Orchestrator / Agent-as-Tool 模式（如 Claude Code 调用 Codex/Subagent、OpenAI Manager 模式、Google ADK Remote SubAgent），在 A36/A37 上由 **HA Master Agent** 统一承接原始请求、路由拆解与有界编排 loop；原 HA 业务封装为**进程内 HA Sub-Agent**，UClaw（及未来新增的其他 Agent）作为**外部 Sub-Agent**。Agent 之间**只通过标准任务协议通信**，传递子任务请求并接收结构化结果，绝不在协议层搬运聊天历史或记忆库。
2. **会话与记忆底座面（独立公共基础服务＋接口抽象＋视角隔离）：**
   统一会话与记忆定位为面向全机多 Agent 的**独立公共基础服务**。HA、UClaw 及后续 Agent 均通过各自的抽象 Provider 接口接入。基础服务内部提供**公共连续层**与**按 Agent 身份硬隔离的私有命名空间**：HA 看到自身视角下的完整数据，UClaw 看到自身视角下的完整数据，内部工具轨迹与专属记忆互不干扰。

### 1.2 A35 与 AI NAS：各自独立运行、存储接口抽象

![A35 与 AI NAS 的独立运行与 Provider 抽象](images/independent-products.png)

图 1：各 Agent 核心业务面向抽象存储接口（Repository / Provider）编程。A35 不启用外部 Sub-Agent，默认装配轻量本地 SQLite Provider；AI NAS 由 UClaw 直接承接顶层会话，装配自有存储或同一套统一会话与记忆基础服务。切换机型无需分支修改 Agent 内部业务代码。

### 1.3 A36/A37：Master + Sub-Agent 协议协作与独立会话记忆底座

![A36/A37 中 Master 协议编排与独立会话记忆底座的关系](images/fused-architecture.png)

图 2：A36/A37 全部用户轮次经 `agent-gateway` 进入 HA Master。紫色箭头为跨进程纯协议协作（仅传任务指令、`session_id` 与结果引用）；绿色双向箭头为各 Agent 通过各自 Provider 独立读写底部的统一会话与记忆基础服务，并支持未来平滑扩展第 N 个外部 Sub-Agent。

### 1.4 系统组件职责

| 组件 | 职责 | 边界约束（不做） |
| --- | --- | --- |
| 语音客户端 / Uliya | 提交原消息、附件/对象引用、`@Expert` 选择及问题回答；展示流式进度与统一结果。 | 不自行判断请求归属哪个 Agent。 |
| `agent-gateway` | 鉴权并注入可信 `x-openid` 与地域头 `x-country`；A36/A37 下按静态路径组将对话/会话请求（`/ag-ui/*`、`/threads*`、语音对话）发往 HA Master，将内置技能/能力/IM 管理请求（`/health`、`/skills/builtin`、`/capabilities`、`/im/connections*` 及预留管理路径）发往 UClaw。 | 不做意图路由，不维护跨 Agent 任务图、outbox/lease 或多任务拼接状态。 |
| **HA Master Agent** | 承接全部用户轮次；执行 Router 与复合拆解；运行有界编排 loop；单域流式直通、多域汇总回复；负责当轮公共会话消息（`session_public`）的起止登记。 | 不绕过 Sub-Agent 构造底层 CLI 参数、可信实体 ID 或高风险确认。 |
| **进程内 HA Sub-Agent** | 复用现有 `TurnRunner` 完整确定性链路（智能家居、音乐、监控、本地知识）；通过 HA Provider 读写 HA 视角上下文，自管 `PendingInteraction` 与执行回执。 | 不感知 UClaw 内部 Expert、文件逻辑或跨进程协议。 |
| **外部 UClaw Sub-Agent** | 经 `SubAgentPort` 接收子任务（Phase 1 复用存量 `AG-UI v2` UDS 接口；Phase 2 演进 `A2A-Lite`）；执行主 Agent / 内置子 Agent 技能并访问自有领域检索索引，返回结构化结果、工具审批/表单追问或后台任务状态。 | 不反向调用 HA；不直接覆盖 HA Master 维护的权威公共时间线。 |
| **统一会话与记忆基础服务** | 面向全机多 Agent 规划的独立公共数据底座（`ug-agent-sessiond`）：**Phase 1 率先支撑 HA Agent**（承载全机权威 `session_public`、`agent_private/ha` 与 `memory/shared`）；**Phase 2 UClaw 适配 Provider 接入**，统一按 `(owner_id, thread_id, agent_namespace)` 实现分层隔离与原子删改。 | 不解释业务语义，不派发任务，也不替代文件/相册/向量知识库等大体量业务检索索引。 |

## 2. Master 路由、单域快路径与有界编排

### 2.1 分流逻辑与 NLU 优先二元域边界路由（Fast-Path + NLU-First）

为避免“主模型规划 → 子模型执行 → 主模型二次总结”拖慢语音首响与 Uliya 首字延迟（TTFT），同时避免要求 `ha_nlu_serv` 提前感知 UClaw 内部专家细节，Master 默认采用 **`FastPathGuard` + `ha_nlu_serv` 二元域边界路由（`NluBoundaryMasterRouter`）**：

```text
用户轮次进入 HA Master（分配 turn_id，登记公共用户原消息）
  ├─ 1. 携带有效 pending_id / sub_task_id 的显式回答、取消或状态查询
  │      └─ 跳过新请求 Router，按活动子任务索引经协议直达原 Sub-Agent
  ├─ 2. 单句 + FastPathGuard 放行 + Primary NLU 命中 HA 已绑定能力（SUPPORTED_TOOL ∈ tool-bindings / PERSONA_DATABASE / COND_TOOL_QUERY）
  │      └─ Stage 1 单域 HA 快路径（~78ms）：复用本次 NLU 结果直通进程内 HA Sub-Agent，原路由路径零改动
  └─ 3. 未命中 HA 域，或含外部域锚点 / 附件 / @专家 / 多句连接词 / 否定或条件标记
         └─ Stage 2 NluBoundaryMasterRouter（0 次额外 4B LLM 路由调用）：
              ├─ 单句非 HA 域（或带外部锚点/附件/@专家） -> Single(UClaw) 直接交由 UClaw 内部路由处理（~2–75ms）
              ├─ 复合句 -> 确定性分句 + 否定/条件护栏 + 逐句 Primary NLU 二元判定：
              │     ├─ 全肯定同属 HA    -> 折叠为 Single(HA)，保留 HA 原生多意图路径
              │     ├─ 全肯定同属 UClaw -> 折叠为 Single(UClaw)，单次执行避免拆成两轮
              │     └─ 跨 Agent / 含否定 -> Composite（OffsetMap 原文切片 + 否定步剔除 + 有界编排）
              └─ 歧义/条件句/表面冲突   -> Clarify（Master 登记路由级挂起并返回澄清提问）
```

> **演进预留：** `LlmMasterRouterClient` 仍保留在 `MasterRouterClient` 可插拔接缝后，后续仅在算法团队交付端侧 SFT/受限解码模型后，按需用于跨轮指代与串行 `Artifact` 依赖拆解；常态单域与并列复合路由全程由 `ha_nlu_serv`（`~65–210ms`）主导，零 4B LLM 路由损耗。

- **HA 单域零改写：** 复用已算出的 Primary NLU 结果进入进程内 HA Sub-Agent，保持既有三语确定性模板回复，禁止生成模型二次改写工具事实。
- **UClaw 单域流式透传：** Master 直接将 UClaw 产生的进度卡片与文本流透传给客户端，流结束后把最终回复写入公共时间线，不增加二次总结耗时；前后台交互窗口默认校准为 `45s`（`[dependencies.uclaw].interactive_deadline_ms` 可配置）。

### 2.2 跨 Agent 复合任务的有界编排 Loop

识别为跨 Agent 复合请求（`Composite`）时，Master 按有界计划驱动 Sub-Agent 协作：

- **并列独立子任务**（如“把客厅灯关了，顺便把下载目录按月整理”）：拆解为 `HA Sub-Agent("把客厅灯关了")` 与 `UClaw Sub-Agent("把下载目录按月整理")`。当前端侧单推理卡形态下按拓扑序优先立即完成确定性的 HA 设备动作，再紧接调度 UClaw，最后将各步结构化终态合并为一条统一回复记入 `session_public`（后续多算力通道就绪后可按同波次无依赖步骤开启并发）。
- **串行依赖子任务**（如“找出昨晚十点门口有人经过的监控片段，存到家庭相册”）：`Step 1` 调 HA Sub-Agent 产出受控 `Artifact`（`clip_refs`）；Master 校验非空后，将 `clip_refs` 放入 `Step 2` 请求的 `resource_refs` 调 UClaw Sub-Agent，最终汇总输出（*注：Master 编排器的 `consume_artifacts_from -> ResourceRef` 链路已就绪，`HaDomainSubAgent` 监控片段文件导出生产端为下一阶段联调交付项*）。

**编排不变量：**

1. **有界循环与单向树拓扑：** 限定 `max_steps <= 3`、`max_subtasks <= 4`、调用树深固定 `depth = 1`（仅允许 `Master -> Sub-Agent`，禁止 Sub-Agent 互调），并受交互窗口与后台租约两级 deadline 约束。所有可执行的跨 Agent 步骤必须源自派发前对用户原话的准入并冻结在持久化计划中；外部 Sub-Agent 若报告部分范围不匹配（`partial_declined`），仅作为诊断或触发面向用户的安全确认，**绝不能依据外部返回内容自动追加设备控制操作**。
2. **前置失败早停与诚实报告：** 串行前步返回 `Failed`、空结果或 `InputRequired` 时立即中止或挂起后续依赖步骤；不承诺跨系统副作用自动回滚，恢复挂起子任务时绝不重跑已完成的前序兄弟步骤。

### 2.3 多轮澄清、新话题打断与后台长任务

- **澄清挂起与恢复（`InputRequired`）：** Sub-Agent 保存内部待确认快照并返回 `(sub_task_id, prompt)`；Master 将追问写入公共时间线并维护 `pending_id -> (sub_agent_id, sub_task_id, remaining_plan)`。用户回答时定向调用该 Sub-Agent 的 `resume`；等待期间若用户发出“把书房灯打开”等明确新请求，Master 正常路由新请求，原 `sub_task_id` 保持独立挂起。
- **后台长任务（`AcceptedBackground`）：** 文件全盘扫描、媒体批处理超过交互窗口时，Sub-Agent 返回后台受理状态与 `sub_task_id`。Master 立即向语音或 Uliya 回复受理结果；后台任务完成后通过状态查询或幂等完成事件向公共时间线追加最终结果摘要。

### 2.4 在 HA 仓库分层中的落位

保持 `homeagentd -> adapters -> homeagent-runtime -> homeagent-core` 生产依赖方向不变：

- `homeagent-core`：定义协议无关的 `SubAgentId`、`SubTaskId`、`SubAgentRequest`、`SubAgentOutcome`、`ArtifactRef` 及会话/记忆分层作用域类型。
- `homeagent-runtime`：现有 `TurnRunner` 封装为实现 `SubAgentPort` 的进程内 `HaDomainSubAgent`（A35 语义与 CLI 评测门禁零破坏）；外层新增 `MasterOrchestrator` 与扩展后的会话/记忆 Repository 端口。
- `adapters/`：新增对接独立会话与记忆基础服务的 `adapter-store-session`（与现有 `adapter-store-sqlite` 并列实现同一组 runtime port），以及对接外部 Sub-Agent 的南向协议适配器（**Phase 1 落地 `adapter-subagent-agui` 对接存量 `uclaw v1.0.0` UDS 接口；Phase 2 演进 `adapter-subagent-a2a`**；均复用工作区既有 `hyper` + `tokio` UDS 栈，零新增第三方 HTTP 依赖）。

## 3. 独立统一会话与记忆基础服务设计

### 3.1 为什么定位为独立公共基础服务

将会话与记忆抽离为独立基础服务（通过 Provider 接口隔离），相比塞入某个 Agent 私有库具备四项工程优势：

1. **最小化 Agent 间耦合：** UClaw 与未来新增 Agent 均沿用各自的 `SessionProvider / MemoryProvider` 编程模型，无需为适配 HA Master 阉割内部记忆工具或改造成特殊的请求回传结构。
2. **净化任务协作协议：** Agent 间协议只需传递 `(session_id, parent_turn_id, task_instruction, resource_refs)`，彻底免除在每次 RPC 请求中序列化历史对话切片、记忆列表与记忆变更提案。
3. **支持多形态与多 Agent 演进：** AI NAS 单 UClaw、A36/A37 双 Agent，乃至后续接入第 3 个独立守护/定时 Agent（包括无人工轮次触发的后台巡检写入记忆），都可直接复用同一底座。
4. **单点隐私合规与备份治理：** 用户在 Uliya 或管控台执行删除会话、清空记忆、账号注销时，由基础服务原子清理公共层及所有 Agent 私有命名空间，不会遗留散落在各进程的孤儿数据。

### 3.2 数据分层与视角隔离模型（既完整连续，又互不干扰）

多 Agent 共用同一存储底座时，若把所有内部消息和记忆混在一张平面表里，UClaw 的长篇工具调用链（如数十步文件枚举 JSON）和自由抽取文本会直接污染 HA 的上下文窗口与确定性门禁。为此，基础服务在 `(owner_id, session_id)` 下强制实行**公共连续层＋Agent 私有命名空间硬隔离**：

| 数据域 | 分区（Namespace） | 写入权限 | 读取可见范围 | 承载内容与隔离作用 |
| --- | --- | --- | --- | --- |
| **会话数据** | `session_public`（公共对话时间线） | 当轮顶层入口 Agent（A36/A37 为 HA Master；AI NAS 为 UClaw）唯一写入 | 同一用户/会话下所有已授权 Agent 及客户端可读 | 用户原话、面向用户的澄清问答、当轮最终统一回复及公开结果引用。保证跨 Agent 对话连续且无重复记账。 |
| **会话数据** | `agent_private/<agent_id>`（如 `ha`、`uclaw`、`agent_x`） | **仅 `<agent_id>` 自身可写** | **仅 `<agent_id>` 自身可读**（服务端按调用方身份硬隔离） | HA 的结构化 `SemanticContext`；UClaw 的多步工具轨迹、Expert 激活态与中间推理。各 Agent 格式自由演进，互不可见。 |
| **长期记忆** | `memory/shared`（分 `user` 与 `home` 两级范围） | 授权 Agent 按受控白名单 schema 与版本号（CAS）受控写入；支持用户显式删改 | 同一用户/家庭授权范围内的各 Agent 可读 | 跨场景通用事实与明确偏好（如家庭成员称谓、房间通用别名、用户显式声明的全局习惯），带 `source_agent` 审计来源。 |
| **长期记忆** | `memory/private/<agent_id>` | **仅 `<agent_id>` 自身可读写** | **仅 `<agent_id>` 自身可读** | UClaw 自动沉淀的文件归档经验、Expert 技能记忆；HA 的领域特定消歧偏好。避免隐式自由记忆跨 Agent 误触发。 |

**各端读取时的“完整视角”投影：**

- **客户端展示视角：** `session_public`（保证 Uliya 与语音历史干净、唯一、连续）。
- **HA 视角：** `session_public ∪ agent_private/ha` ＋ `memory/shared ∪ memory/private/ha`（既能看到上一轮 UClaw 向用户答复了什么以理解“刚才那个相册”等跨轮指代，又绝不会被 UClaw 内部工具链和自由记忆干扰）。
- **UClaw 视角：** `session_public ∪ agent_private/uclaw` ＋ `memory/shared ∪ memory/private/uclaw`（既能看到用户与 HA 的完整历史问答，又能无缝衔接自身过往所有工具轨迹、Expert 状态与专属记忆）。
- **后续 Agent X 视角：** `session_public ∪ agent_private/agent_x` ＋ `memory/shared ∪ memory/private/agent_x`。

### 3.3 跨 Agent 轮次读写时序与两阶段接入路线

根据 `HA100-9395` 实机 `uclaw v1.0.0`（`737b857b`）核查事实，UClaw 当前会话耦合本地 `app.sqlite`（`threads / runs / thread_message_projections`），长期记忆读写虚拟盘下的 `MEMORY.md` / `USER.md`。为兼顾统一底座架构与首期快速交付，采用 **“统一底座先行建设、Phase 1 率先支撑 HA、Phase 2 UClaw 适配并轨”** 的演进时序：

- **Phase 1（HA 率先接入 `ug-agent-sessiond`，客户端单一权威历史）：**
  1. **登记公共用户原话：** 请求到达 HA Master（生成 `turn_id = T1`），Master 经 `adapter-store-session` 向 `ug-agent-sessiond` 的 `session_public` 幂等写入 `UserMessage(T1)`。客户端（Uliya 与语音网关）的 `/threads*` 100% 读取该 `session_public`，用户侧立即获得统一无重复的跨 Agent 会话时间线。
  2. **南向影子线程映射与差量上下文补齐：** Master 调 UClaw 时，`adapter-subagent-agui` 按 `(owner_id, scope_key, security_tier)` 映射 UClaw 内部影子线程 `remote_thread_id`；若 `public_threads.content_revision` 相比上次同步已推进（说明中间发生过 HA 轮次），Adapter 自动提取缺失的同安全等级公开问答摘要作为只读上下文前缀随本次指令传入，UClaw 内部暂保 `app.sqlite` 与 `MEMORY.md` 零大改运行。
  3. **登记公共汇总回复：** UClaw 返回结果后，HA Master 汇总本轮所有 Sub-Agent 终态，向 `ug-agent-sessiond` 的 `session_public` 唯一写入 `AssistantMessage(T1)`。
- **Phase 2（目标统一态，UClaw 适配 `SessionMemoryProvider` 接入 `ug-agent-sessiond`）：**
  1. Master 经 `A2A-Lite` 仅传 `(session_id, parent_turn_id = T1, sub_task_id = ST1)` 与指令/对象引用，退役影子线程与差量前缀注入；
  2. UClaw Provider 调 `/v1/views/turn-context` 直接读取 `session_public ∪ agent_private/uclaw` 及 `memory/shared ∪ memory/private/uclaw`；
  3. 因存在 `parent_turn_id`，UClaw Provider 自动将内部推理与工具轨迹写入 `agent_private/uclaw`，**不向 `session_public` 重复插入子指令或局部回复**（AI NAS 独立运行 `parent_turn_id` 为空时则正常写 `session_public`）。

### 3.4 性能、一致性与不放入基础服务的边界

- **本地低时延通信：** 同机部署通过 Unix Domain Socket（UDS）访问基础服务，单次读写控制在毫秒级；HA 单域语音快路径可在工具执行返回后立即启动播报，并同步完成本轮记录提交。
- **幂等、版本与故障策略：** 消息写入按 `(session_id, turn_id, role)` 幂等去重；`memory/shared` 更新校验 `revision` 乐观锁，删除写入带时间戳墓碑使各端短缓存立即失效。在配置启用基础服务的机型上，服务不可用时返回明确错误或只读降级，**禁止静默切回各进程本地库造成双写分叉**。
- **明确不放入基础服务的两类数据：**
  1. **海量业务检索索引**（NAS 文件目录树、相册人脸/向量索引、影视元数据、文档知识切片）仍归 UClaw 及底层搜索索引服务（`search-index-service`）维护；
  2. **实时待确认授权快照与底层执行回执**（如 HA `PendingInteraction`、UClaw 待确认高风险文件清单）仍由各自执行 Agent 自管（或存于各自硬隔离私有表），其他 Agent 即使看到公共历史也无权代为消费确认。

## 4. Sub-Agent 通信协议评估：`call run` 与 A2A 裁剪

### 4.1 更精简的内部 `SubAgentPort`

由于会话历史与长期记忆已下沉至独立基础服务，`SubAgentPort` 不再搬运任何上下文历史切片或记忆提案，保持极简纯任务语义：

| 操作 | 请求核心字段 | 响应核心字段 |
| --- | --- | --- |
| `invoke` | `trusted_subject` (`x-openid`)、`session_id`、`parent_turn_id`、`idempotency_key`、`locale`、`deadline`、`task_instruction`、`resource_refs`、可选 `expert_hint` | 流式事件（`Progress`、`TextDelta`）＋终态 `SubAgentOutcome`：`Completed { reply, artifacts }` / `InputRequired { sub_task_id, prompt, schema }` / `AcceptedBackground { sub_task_id, reply }` / `Failed { code, message }` |
| `resume` | `trusted_subject`、`session_id`、`parent_turn_id`、`sub_task_id`、`idempotency_key`、`user_reply`、`deadline` | 同 `invoke` 流式事件与终态 `SubAgentOutcome` |
| `query` | `trusted_subject`、`sub_task_id` | 任务状态（`working / input_required / completed / failed / canceled`）、最新进度与已产出 `artifacts` |
| `cancel` | `trusted_subject`、`sub_task_id` | 取消结果（`canceled / already_completed / cancel_pending`），已发生副作用如实说明 |

### 4.2 协议评估与两阶段演进路线（Phase 1 `AG-UI v2` 适配 → Phase 2 `A2A-Lite`）

1. **全量 A2A 不是必须的，裁剪后的 `A2A-Lite` 是长期标准外部子任务协议。** 原增补方案过重是因为将 `agent-gateway` 任务图编排器、outbox/lease、动态发现与会话同步捆绑在一起。现在编排归 HA Master、会话记忆归独立基础服务，南向协议只需聚焦单跳子任务执行。
2. **结合 `uclaw v1.0.0` 实机现状的两阶段务实演进：**
   - **实机核查事实（2026-11-24 `HA100-9395` 更新）：** 已部署的 `uclaw v1.0.0` 单文件包尚未包含 A2A 端点，完整实现了 30 个路由的 **AG-UI v2 接口**（`/threads`、`/ag-ui/run`、`/events`、`/runs/{id}`、`/resume`、`/cancel`）；当前真机 `uclaw_serv` 监听在 loopback TCP `*:18080`（`/volume2/@uclaw/http/` 尚未生成 `uclaw_serv_http.sock`）。`adapter-subagent-agui` 已实现 **UDS 优先 + Loopback TCP 自动回落**，当前真机直连与后续切换生产 UDS 均可无缝兼容。
   - **Phase 1（`adapter-subagent-agui`，零等待打通实机联调）：** 在 `SubAgentPort` 之下先提供 `AG-UI v2` 南向适配器，直接复用 `uclaw v1.0.0` 现成接口完成单域流式透传、双类型中断恢复（`tool_approval` + 动态表单 `ask_user`）、粘性附件清理（`attachmentAction: "clear"`）及受控导出文件路径（`AttachmentRef`）跨步传参，无需等待 UClaw 重写协议栈即可跑通端到端业务。
   - **Phase 2（`adapter-subagent-a2a`，演进标准 `A2A-Lite`）：** 待 UClaw 排期补齐原生子任务端点（或接入第 3 个外部专业 Agent）时，切换至 `A2A-Lite` 适配器，原生获得客户端预生成 `taskId`、必选 `x-idempotency-key` 与强类型 `Artifact`，`MasterOrchestrator` 编排主干零改动。

**Phase 2 目标标准协议（`A2A-Lite`）裁剪清单：**

| 协议能力 | 裁剪决定 | 依据 |
| --- | --- | --- |
| `Message` + `Part`（`Text` / `Data` / `File`）、`contextId` | **保留** | 原生承载 `task_instruction`、`parent_turn_id / expert_hint`、`resource_refs` 与 `session_id` 关联。 |
| `Task` 状态机与结构化 `Artifact` | **保留** | 原生表达 `working / input-required / completed / failed / canceled` 及跨步产物引用。 |
| 4 个基础接口（发送/流式、查单、取消） | **保留** | 单一 HTTP+JSON/SSE over UDS/Loopback，覆盖实时流式、挂起恢复与后台长任务管理。 |
| `/.well-known/agent-card.json` 动态发现与在线版本协商 | **裁掉** | 同机固定部署，采用静态配置注册能力边界与地址。 |
| Push Notifications / Webhook 回调 | **裁掉** | 同机连接稳定，SSE 流＋`GetTask` 查询足够，省去反向回调鉴权与重试队列。 |
| gRPC / JSON-RPC 多协议双栈绑定 | **裁掉** | 仅保留一套 HTTP+JSON/SSE 绑定。 |
| A2A 远端 `Task.history` 持久聊天库 | **裁掉** | 会话与记忆已由独立基础服务统一持久化。 |
| `agent-gateway` 侧 DAG 协调器（`task_edges / outbox / lease`） | **彻底移除** | 编排统一在 HA Master 的有界 loop 内完成。 |
| 可信身份头 `x-openid` 与业务 `idempotencyKey` | **必选增强** | 补齐 A2A 规范中可选（`MAY`）的幂等要求，防止重试重复执行文件或设备副作用。 |

## 5. 联合验证路径

对照 [Spec 第 6 节](SPEC.md#6-验收要点)，按五条端到端路径组织联调与回归：

1. **存储接口隔离与视角验证：** 分别以 HA 身份、UClaw 身份和模拟第三 Agent 身份读写统一会话与记忆基础服务 → 验证各方均能读到完整 `session_public` 与 `memory/shared`，同时无法越权读取或污染其他 Agent 的 `agent_private/*` 与 `memory/private/*`。
2. **单域快路径与零重复记账验证：** 分别执行纯 HA 语音控灯与纯 UClaw 文件整理 → 验证 HA 零额外生成调用、UClaw 流式无阻塞透传，且 `session_public` 每轮仅有一条用户消息和一条最终回复。
3. **跨 Agent 并列与串行编排验证：** 验证“关客厅灯＋按月整理下载目录”（并列）与“查监控片段＋存入家庭相册”（串行 `Artifact` 传参），以及前步为空/失败时后步早停。
4. **澄清恢复、新话题打断与长任务验证：** 验证 UClaw `input-required` 定向恢复不重跑已完成的 HA 步骤、等待期间新发家居指令互不干扰，以及后台长任务断开客户端后的查询、取消与结果回写。
5. **多产品形态回归：** 验证 A35（装配本地 SQLite Provider、无外部 Sub-Agent）与 AI NAS（UClaw 顶层入口模式）在不改动各自业务代码的前提下独立通过回归。

## 6. 与 1130 代码基线及 `uclaw v1.0.0` 实机包的衔接说明

对照 `release_A35_20261130` 代码结构与 `HA100-9395` 实机 `uclaw v1.0.0`（`737b857b`）现状：

- **统一会话与记忆基础服务（新建独立仓库 `agent-session-service`）：** 编译守护进程 `ug-agent-sessiond`（Rust + SQLite WAL 单写多读池 + UDS HTTP/JSON）。**Phase 1 率先接入 `ha_agent`**，承载全机权威 `session_public`、`agent_private/ha` 与 `memory/shared`；**Phase 2 对接 UClaw Provider**。
- **HA 侧：** A35 与 A36/A37 共用单一入口 `MasterOrchestrator`（实现 `TurnRunner`）；北向对齐真实 Uliya 合同（解析富文本 `UserMessageMention`、`mode: "default" | "yolo"`、`AttachmentRef.type`、`attachmentAction`、内联 `regenerateOf` 及 `tool_approval` / 动态表单 `ask_user` 恢复载荷）；现有 `HomeAgentTurnRunner` 剥离顶层公共记账封装为进程内 `HaDomainSubAgent`；新增 `adapter-store-session` 与 Phase 1 `adapter-subagent-agui`（Phase 2 扩展 `adapter-subagent-a2a`）。
- **UClaw 侧：** **Phase 1 保持现有 `v1.0.0` 业务代码与内部存储不变**，仅收敛受管服务权限与推理网关环境变量配置；**Phase 2** 新增 `A2A-Lite` UDS 端点并将会话投影与虚拟盘 `MEMORY.md` 钩子适配至 `ug-agent-sessiond`。
- **`agent-gateway` 侧：** A36/A37 下按静态路径组将对话与会话接口（`/ag-ui/*`、`/threads*`、语音对话）发往 HA Master，将 UClaw 实际暴露的管理接口（`/health`、`/skills/builtin`、`/capabilities`、`/im/connections*` 及预留管理路径）带 `x-country` 地域头转发至 UClaw。

## 7. 分块详细设计导航

各子系统的接口 JSON Schema、SQLite DDL、状态机与代码级改造点见 [`detailed/`](detailed/README.md)：

| 模块 | 文档 | 核心内容 |
| --- | --- | --- |
| 总索引与全局 ID 约定 | [detailed/README.md](detailed/README.md) | 架构锚点定案、跨模块 ID 不变量、两阶段落地路线。 |
| 模块 1：Sub-Agent 协议 | [detailed/01-subagent-protocol.md](detailed/01-subagent-protocol.md) | 统一 `SubAgentPort`、Phase 1 `AG-UI v2` 存量适配规范与 Phase 2 `A2A-Lite` 标准契约。 |
| 模块 2：会话与记忆服务 | [detailed/02-session-memory-service.md](detailed/02-session-memory-service.md) | `agent-session-service` 四分区 SQL 表、HA 率先接入方案与 UClaw Phase 2 适配指引。 |
| 模块 3：Master 路由与编排 | [detailed/03-master-orchestrator.md](detailed/03-master-orchestrator.md) | 三级入口分流、领域重叠边界、`MasterRouter` 契约、有界编排状态机与挂起恢复表。 |
| 模块 4：HA 存量改造与装配 | [detailed/04-ha-runtime-adaptation.md](detailed/04-ha-runtime-adaptation.md) | `TurnRunner` 拆分、路由模型预算隔离、真实 Uliya 请求/双中断恢复对齐、缓存同步与 12-Crate 装配。 |
| 模块 5：Gateway 与端到端集成 | [detailed/05-gateway-and-integration.md](detailed/05-gateway-and-integration.md) | `agent-gateway` 真实路由校准、语音核验分级、后台通知队列与实机部署治理。 |
| 模块 6：算法路由契约与评测门禁 | [detailed/06-master-router-eval-and-contract.md](detailed/06-master-router-eval-and-contract.md) | `MasterRouterInput v1.2` / `MasterRouteDecision` 完整 Schema、轻量域判别 + LLM 拆解路线与 8 类三语黄金评测门禁。 |

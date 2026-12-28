# 模块 4：HA 存量 Runtime 改造与 Crate 装配详细设计

> [!NOTE]
> **方案演进提示**：最新独立主控 `ug-master-agent` 详细设计、三路线对比与 HA100 真机压测见 [`master-agent/`](master-agent/README.md) 及原型 [`../poc/master-agent/`](../poc/master-agent/README.md)；本文保留原 v7.4 进程内方案供顶层文档兼容对照。

**对应总纲：** [Spec](../SPEC.md) §2、§6 · [Design](../DESIGN.md) §2.4、§6 · **基准分支：** `ha_agent` `origin/release_A35_20261130` (`c302adc9`) · **涉及团队：** HA（Rust 研发团队）。

## 1. 改造原则：单一主干、A35 零语义退化

对照仓库 [AGENTS.md](../../../AGENTS.md) 架构规范，本次改造遵循三项刚性约束：

1. **保持单一执行主干：** 不建立“A35 一套入口、A36/A37 另一套入口”的双路径。北向 `adapter-gateway-agui` 依然只持有一个 `Arc<dyn TurnRunner>`，该实现统一为 `MasterOrchestrator`。在 A35 配置下（无外部 Sub-Agent、挂载本地 `SqliteStore`），请求经顶层准入与 Stage 0/1 直接进入进程内 `HaDomainSubAgent`，语义判定、CLI 编译与回复渲染与改造前 100% 等价。
2. **保持生产依赖方向：** `homeagentd -> adapters -> homeagent-runtime -> homeagent-core`，不在 `homeagent-core` 或 `homeagent-runtime` 引入 HTTP/UDS/SQLite 具体库。
3. **A35 评测门禁零豁免：** 442 条 `semantic_gold.csv`、`tapd_915_bug_regression.csv` 与 `cli_ground_truth.csv` 静态及实机门禁必须原样通过。

---

## 2. 顶层准入/记账上移与 `HaDomainSubAgent` 封装

### 2.1 存量耦合点定位

在 `c302adc9` 代码基线中，`HomeAgentTurnRunner`（`crates/homeagent-runtime/src/runner/mod.rs` 与 `conversation_recording.rs`）同时捆绑了**三类不同层级的职责**：

1. **顶层轮次幂等准入与回执重放：** 调用 `TurnAdmissionRepository::admit(turn_id, request_digest)` 拦截同 `turn_id` 异参冲突或重放已完成 `TurnReceipt`；
2. **顶层公开会话记账：** 调用 `prepare_and_persist_user_message` 与 `persist_turn_record` 读写 `ConversationRecordRepository`（含重生成 CAS 校验）；
3. **HA 领域确定性执行：** 驱动 `HomeAgentTurnProcessor` 完成 NLU/LLM 规划、Grounding、权限校验、`PendingInteraction` 创建/恢复、`ExecutionJournal` 原始 CLI 审计、`DomainContextRepository`（`SemanticContext`）更新与三语模板回复渲染。

若把（1）或（2）留在 `HaDomainSubAgent` 内：纯 UClaw 请求将失去顶层 `turn_id + request_digest` 幂等保护，且复合请求会产生双写会话或重试重路由漂移。

### 2.2 拆分重构方案（上移 `TurnAdmission` 与公共记账）

将现有 `runner/` 拆分为职责正交的上下两层：

```text
adapter-gateway-agui
   │  调用 Arc<dyn TurnRunner>::run_turn(...)
   ▼
MasterOrchestrator (实现 TurnRunner)
   ├── 1. 顶层幂等准入与重放：TurnAdmissionRepository (HA 本地库，覆盖纯 HA / 纯 UClaw / 复合全部请求)
   ├── 2. 不可变路由与子任务索引：MasterTurnPlanRepository (派发前冻结 target 与 sub_task_id)
   ├── 3. 唯一公共会话与重生成记账：ConversationRecordRepository (写 session_public)
   │
   ├──► [进程内] HaDomainSubAgent (实现 SubAgentPort)
   │       └── 内部驱动现有 HomeAgentTurnProcessor：
   │             • 读写 PendingInteractionRepository（HA 本地库：设备消歧与高风险确认快照）
   │             • 读写 ExecutionJournal（HA 本地库：底层 CLI 命令执行日志）
   │             • 读写 DomainContextRepository（A35 写本地库；A36/A37 写 agent_private/ha）
   │             • 不再持有 TurnAdmissionRepository 或 ConversationRecordRepository！
   │
   └──► [跨进程] AgUiSubAgentAdapter（Phase 1）/ A2aLiteSubAgentAdapter（Phase 2，实现 SubAgentPort，A35 不注册）
```

- **A35 与无 `threadId` 请求行为等价性证明：** A35 启动时 `MasterOrchestrator` 挂载本地 `SqliteStore` 的 `TurnAdmissionRepository`、`SqliteConversationRecordRepository` 与唯一的 `HaDomainSubAgent`。有 `threadId` 时单轮执行顺序为 `admit -> freeze_plan -> persist_user_message -> HaDomainSubAgent -> persist_turn_record -> complete_admission`；**当已认证请求省略 `threadId` 时（对齐 `c302adc9` `conversation_recording.rs:451`），`MasterOrchestrator` 以 `scope_key = "session:{session_id}"`（`thread_id = NULL`）冻结计划并正常执行，自动跳过公共会话记账，与既有请求合同 100% 兼容**。
- **`/dry-run` 兼容：** `TurnRunner::preview_turn` 在 A35 下直通 `HaDomainSubAgent` 生成 `TurnPreview`；在 A36/A37 下命中单域 HA 同样返回完整原始 CLI 预览，确保 `run_a35_calibrated_gate.py` 零改动运行。

### 2.3 `Primary NLU` 预计算结果复用接缝

在 `crates/homeagent-runtime/src/application.rs` 扩展子任务调用上下文：

```rust
pub struct HaSubAgentContext {
    pub original_utterance: String,
    pub assigned_original_byte_span: Option<OriginalByteSpan>, // 经 OffsetMap 映射的原文 UTF-8 字节区间 [start_byte, end_byte)
    pub precomputed_primary_nlu: Option<ToolCallNluResponse>,
    pub shared_space_aliases: Vec<SpaceAliasRule>,
}
```

当 `MasterOrchestrator` 在 Stage 1 通过确定性 `FastPathGuard` 并调用 `ToolCallNluClient` 获得 `SUPPORTED_TOOL` 时，将该响应注入 `precomputed_primary_nlu`；在复合步骤下，Runtime 先在 `InputPreprocessor` 归一化文本上定位分句并经既有 `OffsetMap`（`preprocess.rs:84`）还原为原始 `original_utterance` 的 UTF-8 字节区间 `assigned_original_byte_span`，使 `HaDomainSubAgent` 直接基于精确原文切片与原话上下文完成语义准入和否定/条件核验，绝不因空白折叠导致坐标错位。

### 2.4 已落地的运行期隔离与稳定性加固（`ha_agent-a36-dev` 基线必守合同）

1. **NLU 优先路由与可选 LLM 路由预算独立隔离：** 默认装配 `NluBoundaryMasterRouter`（0 次额外 4B LLM 调用，按 `ToolBindingCatalog::supported_tool_names()` 判定 HA 域边界）；若按需显式启用 `LlmMasterRouterClient`，其通过 `TurnControl::claim_master_router_call()` 与 `ModelCallCoordinator::complete_master_router()` 使用独立的 1 次路由模型配额，绝不扣减下游 `HaDomainSubAgent` 既有的 `model_call_limit = 1` 预算。
2. **`device_public` 公共主体全链路贯通与最小权限白名单：**
   - 网关层将 `ConversationCallerContext` 透传至 `spawn_run_task` 与 `preview_response`（兼容 `x-device-principal`、`(x-origin-device-type, x-origin-device-sn)`、`x-origin-device-id` 及裸 `x-origin-device-sn`）；
   - `decorate_outcome` 在所有 `ActionPlan.metadata` 写入 `security_tier` 与 `subject_kind`；
   - 授权层将 `device_public` 严格限制在 `smart_home.{catalog_snapshot,control_execute,scene_apply}` 白名单内，`adapter-cli` 仅对白名单智控操作经本机 `identity_discovery`（`-get-openid`）解析执行身份并全程脱敏，拒绝音乐/监控/自动化等个人域操作。
3. **崩溃孤儿恢复与复合步骤断点续接：** `MasterBackgroundWorker::recover_orphaned_now()` 在守护进程启动进入巡检循环前即扫描 `foreground_running` 绑定对账并即时投递 outbox 通知；复合计划按步调用 `merge_plan_step_outcome` 持久化已完成步骤，并在恢复/重启时跳过已完成前序步骤；用户消息采用确定性 `public_run_id` 前缀 ID，支持初轮重试幂等与多轮恢复不冲突。
4. **冲突重放保护：** 当 `TurnAdmissionRepository` 返回 `AdmissionConflict` 时，`SseTurnEventSink::finish_error` 仅向当前冲突连接输出临时 `RUN_ERROR` 事件，绝不覆写已落盘原运行记录的 `Completed` 等权威状态。

---

## 3. 北向 `adapter-gateway-agui` 合同对齐

### 3.1 对齐 `092ce76c` 与实机 `uclaw v1.0.0` 的 `AgUiRunRequest` 合同

对照 `agent-gateway` `092ce76c`、实机 `uclaw v1.0.0` `/api/openapi.json` 及 `crates/adapters/adapter-gateway-agui/src/lib.rs` 源码核查，北向请求解析需修正四项真实字段契约，避免静默丢弃附件、`@专家` 或误拒合法参数：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    File,
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UliyaAttachmentRef {
    #[serde(rename = "type", default)]
    pub kind: Option<AttachmentKind>,
    #[serde(default)]
    pub file_id: Option<i64>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub file_category: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub folder_path: Option<String>,
    #[serde(default)]
    pub file_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MentionKind {
    Expert,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMessageMention {
    pub kind: MentionKind,
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UliyaExecutionMode {
    Default,
    Yolo,
}
```

**四项字段解析与分流校验准则：**

1. **`paths` 与 `attachmentAction`（强业务输入，Fail-Closed）：**
   - `paths` 缺省、`null` 或 `[]` 均视为当轮未新增选中附件；客户端显式清空历史粘性附件时传 `attachmentAction: "clear"`（纳入 `TurnSurfaceHints::attachment_action`）；
   - 一旦客户端非空传入 `paths`，元素**必须符合 `UliyaAttachmentRef` 对象结构，且每项至少包含有效的 `file_id` 或非空 `folder_path`**（单次最多允许 100 项，路径不含控制字符）。若类型不符（如误传裸数字或空对象），直接返回 `400 Bad Request`，**绝不静默丢弃附件后在错误范围上执行整理/删除**。
2. **富文本 `message.content` 中的 `UserMessageMention`（`@专家` / `/工具`）：**
   - 核查 `lib.rs:1833` 可知，现有 `message_text` 在遇到 `Value::Array` 时仅提取 `part.get("text")`，会把真实前端发来的 `{ "type": "mention", "kind": "expert" | "tool", "id": "file-agent", "label": "文件管理" }` 节点静默丢弃；
   - **改造规则：** 解析 `message.content` 数组时同步提取 `UserMessageMention` 列表存入 `TurnSurfaceHints::mentions`（与旧兼容顶层 `experts` 一并参与 `FastPathGuard`、Stage 2 冲突判定、`request_digest` 及南向透传），同时在拼装 `original_utterance` 时将内联 mention 渲染为规范文本片段（如 `@文件管理`）以保持 `OffsetMap` 字节坐标连续可追溯。
3. **`mode`、`model`、`skills`、`think` 与设备语音识别键对齐：**
   - 实机 OpenAPI 确认 `mode` 为工具权限开关 `enum: ["default", "yolo"]`（映射为 `Option<UliyaExecutionMode>`），模型选择独立存于 `model: Option<String>`；连同 `skills: Vec<String>`、`think: Option<bool>` 一并纳入 `TurnSurfaceHints`；
   - `ASSISTANT_SURFACE_KEYS`（`lib.rs:402`）同步扩充为 `["experts", "skills", "paths", "attachmentAction", "mode", "think", "regenerateOf"]`，确保 `looks_like_device_voice` 判定零偏差。
4. **双入口兼容的两阶段重生成（内联 `regenerateOf` ＋ 独立 `/regenerate` 路由）：**
   - 实机 `uclaw v1.0.0` 支持在 `POST /ugreen/v2/assistant/ag-ui/run` 直接传入 `regenerateOf: "<target_assistant_message_id>"` 且允许此时省略 `message`；同时 `agent-gateway` `default_operations.go:28` 注册了 `POST /ugreen/v2/assistant/ag-ui/threads/{thread_id}/regenerate`；
   - **统一处理（含完整输入快照持久化与还原）：** 首次登记 `user` 消息时，同步持久化有界 `input_snapshot_json`（`<= 64 KB`，保存当轮 `paths`、`mentions`、`experts`、`skills`、`mode`、`think`）。当 `RunRequest.regenerate_of` 非空（或请求命中 `/regenerate` 路由）且省略 `message / paths` 时，**在 `lib.rs:1480` `EMPTY_RUN_INPUT` 空文本拦截之前**，先调用纯只读 `ConversationRecordRepository::prepare_message_regenerate` 校验目标 `assistant` 消息并还原配对 `user_message` 的原话文本与 `input_snapshot_json`（若客户端在重生成请求中显式传入新表面参数则以显式值为准；若旧历史记录缺失 `input_snapshot_json` 且语义依赖未提供的选中附件，则拒绝自动盲跑并提示用户重新选择对象）；随后以新 `run_id` 重新执行全链路权限与 ACL 校验，仅在成功提交 `record_turn` 时原位 CAS 替换目标回复并递增 `mutation_revision`。

### 3.2 `AgUiRunRepository` 核验等级隔离、64 位中断映射与双类型恢复兼容（`resume.rs`）

北向客户端只订阅顶层 `run_id` 的 SSE 流（`/ag-ui/runs/{run_id}/events`），由 `MasterOrchestrator` 统一分配单调递增的 `seq: u32`。结合 `c302adc9` 的 `agui_run.rs`、`resume.rs` 与实机 `uclaw v1.0.0` 双中断模型，必须同步补齐四项北向运行保证：

1. **Run 全入口绑定与校验 `security_tier`（堵住同 `owner` 降级回放/取消漏洞）：**
   - 核查 `c302adc9` 的 `adapter-gateway-agui` 与 `agui_run.rs` 可知，现有 `/runs/{id}`（快照）、`/runs/{id}/events`（SSE 回放与实时订阅）、`/runs/{id}/cancel`（取消）与 `/runs/{id}/resume`（恢复）仅校验 `owner_subject`。在设备绑定账号模式下，`verified` 与 `device_bound_unverified` 共享同一 `owner_subject`，若不校验核验等级，未核验方持有原 `runId` 仍可回放敏感 SSE 或取消主人的活动运行。
   - **改造规则：** 在 `RegisterAgUiRun`、`ha_runs` 表（新增 `security_tier TEXT NOT NULL DEFAULT 'verified'`）及内存 `ActiveRunRegistry::ActiveRun` 中持久绑定创建时的 `security_tier`（并在 `session_service` 模式下移除 `SqliteAgUiRunRepository::register_run` 对本地空表 `ha_threads` 的查询，改由前置 `ConversationRecordRepository` 校验线程归属与等级）；北向 **快照查询、事件流订阅/回放、活动取消、中断恢复四个入口** 统一校验调用方当前核验等级是否匹配 `run.security_tier`，不匹配立即返回 `403 Forbidden`。
2. **北向 64 位十六进制 `public_interrupt_id` 双向映射：**
   - 外部 Sub-Agent 返回任意非空南向标识 `remote_interrupt_id`（如 `int_019a8c99`）时，`MasterOrchestrator` 确定性派生 64 位小写 hex `public_interrupt_id = hex(sha256("ugreen-subagent-interrupt-v1:" || sub_task_id || ":" || remote_interrupt_id))`，在 `master_subtask_bindings` 中与 `remote_run_id` 一并双向保存；北向中断事件与公共确认卡统一暴露 64 位 hex `public_interrupt_id`。
3. **扩展 `resume.rs` 支持外部 `tool_approval` 与多字段动态表单 `ask_user`（禁止静默误取消）：**
   - 核查 `resume.rs:156-163` 与 `250-270` 可知：现有代码仅反序列化 `AnswerPayload::Answers { answers: BTreeMap<String, String> } | Skip` 并强调 `ClarificationAnswer::new`（要求 `answers.len() == 1`），一旦遇到 UClaw 的高风险工具审批 `{ "kind": "approval", "decision": "approve" | "reject" | "always_approve" }` 或含多字段/多选数组的 `ask_user` 动态表单，就会落入 `Err(_)` 分支直接将挂起任务当取消处理！
   - **改造规则：** `resume_run` 先完成 64 位 hex `public_interrupt_id` 格式校验、`owned_run` 归属与 `security_tier` 校验，再查询挂起归属：
     - **归属进程内 `HaDomainSubAgent`：** 保持现有 `AnswerPayload` → `ClarificationAnswer::new`（单槽字符串键值）及语义回退逻辑 100% 不变；
     - **归属外部 Sub-Agent（如 `uclaw`）：** 解析强类型 `ExternalInterruptResumePayload`——支持 `Approval { decision: Approve | Reject | AlwaysApprove }`、`Answers { answers: BTreeMap<String, Value> }`（允许 `1..=32` 个表单字段、单载荷 `<= 16 KB`）及显式 `Skip`；若载荷 JSON 结构非法，明确返回 `400 Bad Request` 提示修正，**绝不静默取消仍在等待确认的子任务**。
4. **后台确认卡续接 Run（`continuation_run_id`）兼容 `resume.rs:337` 状态门禁：**
   - 返回 `AcceptedBackground` 的初始 `run_A` 已正常收口为 `Completed`（唯一终态不可逆），而 `resume.rs:337` 仅允许 `AwaitingApproval | Running` 的 Run 恢复。
   - 当后台任务转入挂起态（UClaw `awaiting_approval / ask_user` 或 Phase 2 `input-required`）时，Master 在本地 `AgUiRunRepository` 原子注册新续接运行 `continuation_run_id`（继承原任务的 `owner_id` 与 `security_tier`，初始状态 `AgUiRunStatus::AwaitingApproval`，`save_resume_context` 绑定 `(sub_task_id, public_interrupt_id, thread_id)`），确认卡携带 `runId = continuation_run_id` 与 64 位 `public_interrupt_id`；若用户未点卡而通过新消息回答，消费中断的同一本地事务将未使用的 `continuation_run_id` 置为 `Cancelled`。

---

## 4. 内存上下文缓存（`SemanticLlmHistoryCache`）基于 `security_tier` 与 `contentRevision` 同步

针对 `crates/homeagent-runtime/src/conversation/llm_history.rs` 的 4 轮 / 5 分钟内存缓存：
1. **核验等级硬分区：** 缓存键由 `(owner, session, thread)` 升级为 `(owner, session, thread, security_tier)`，同时 `PendingInteractionRepository` 也绑定创建时的 `security_tier`，杜绝 `device_bound_unverified` 语音命中或恢复 `verified` 会话缓存与挂起项。
2. **版本校验替代行号校验：** 由于原位重生成更新（`UPDATE`）和删除较早消息不会改变末尾 `message_seq`，缓存一致性统一校验线程单调版本号 `content_revision`：
   - **A35（`SqliteStore`）模式：** 保持现有进程内缓存更新与重生成/删除联动清理逻辑不变。
   - **A36/A37（`SessionService`）模式：** 缓存条目记录 `(thread_id, security_tier, cached_content_revision, turns)`。读取近期上下文时调用 `POST /v1/views/turn-context` 并传入 `knownThreadContentRevision = cached_content_revision`：若 `threadExists == false` 立即驱逐；若 `publicMessagesUpToDate == true` 直接复用；若 `contentRevision` 已推进则用最新 `publicMessages` 原子替换。

---

## 5. Workspace Crate 划分与依赖策略评审

对照 [AGENTS.md §1](../../../AGENTS.md#1-固定架构)，不新增业务 Crate（`MasterOrchestrator`、`FastPathGuard` 与 `SubAgentPort` 均位于 `homeagent-runtime/src/master/`）。**Phase 1 按独立外部 IPC 故障边界新增 2 个薄 Adapter Crate（Workspace 由 10 增至 12 个 Crate，已合入 `ha_agent-a36-dev` 并通过 `check_repository_policy.py` 与 `clippy -D warnings`）**；Phase 2 按需引入或替换 `adapter-subagent-a2a`：

| 新增 Crate 路径 | 交付阶段 | 独立职责与故障模型 | 允许依赖方向 | 新增第三方依赖 |
| --- | --- | --- | --- | --- |
| `crates/adapters/adapter-store-session` | **Phase 1** | 封装对接 `ug-agent-sessiond` 的 UDS HTTP/JSON 客户端，实现 `ConversationRecordRepository`、`DomainContextRepository` 与 `SharedMemoryRepository`。 | `adapter-store-session -> homeagent-runtime -> homeagent-core`（可选 `homeagent-otel`） | **0 个**（复用工作区既有 `hyper` + `tokio` UDS 栈）。 |
| `crates/adapters/adapter-subagent-agui` | **Phase 1** | 封装对接存量 `uclaw v1.0.0` UDS `AG-UI v2` 客户端（`{code,msg,data}` 信封解包、影子线程映射、SSE 终态主动断流、粘性附件清理与断流 `lastRunId` 探查）；与北向 `axum` 服务端隔离。 | `adapter-subagent-agui -> homeagent-runtime -> homeagent-core`（可选 `homeagent-otel`） | **0 个**（复用根 `Cargo.toml` 既有 `hyper 1.10`、`hyper-util`、`http-body-util`、`tokio` `UnixStream`、`serde_json`）。 |
| `crates/adapters/adapter-subagent-a2a` | **Phase 2** | 封装标准 `A2A-Lite` HTTP+SSE over UDS 客户端编解码、双阶段期限与预生成 `taskId` 幂等恢复，供 UClaw Phase 2 及第 3 个外部 Sub-Agent 使用。 | `adapter-subagent-a2a -> homeagent-runtime -> homeagent-core`（可选 `homeagent-otel`） | **0 个**（同上复用既有 `hyper` + `tokio` UDS 栈）。 |

提交新增 Crate 的同一 MR 中，同步更新根 `Cargo.toml`、`docs/ARCHITECTURE.md` 与 `scripts/check_repository_policy.py` 的允许列表及依赖方向检查。

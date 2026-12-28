# 模块 1：与外部 Sub-Agent（UClaw）交互协议详细设计

> [!NOTE]
> **方案演进提示**：最新独立主控 `ug-master-agent` 详细设计、三路线对比与 HA100 真机压测见 [`master-agent/`](master-agent/README.md) 及原型 [`../poc/master-agent/`](../poc/master-agent/README.md)；本文保留原 v7.4 进程内方案供顶层文档兼容对照。

**对应总纲：** [Spec](../SPEC.md) R2–R6、R10、P7 · [Design](../DESIGN.md) §4 · **涉及团队：** HA（Rust 调用方）、UClaw（TypeScript 服务端）及后续接入的外部专业 Agent。

## 1. 设计决策与两阶段协议演进边界

基于 `HA100-9395` 实机 `uclaw v1.0.0`（`gitCommit: 737b857b`）核查结果，UClaw 单文件包当前尚未包含 A2A 服务端代码，但已在本地 Unix Domain Socket 完整实现了 30 个路由的 **AG-UI v2 协议栈**。为兼顾首期快速实机打通与长期多 Agent 标准扩展，外部子任务通信采用 **“内部冻结单一 `SubAgentPort`，南向分两阶段平滑演进”** 的设计：

1. **内部抽象一次冻结（`SubAgentPort`）：** `MasterOrchestrator` 仅面向纯领域接口 `SubAgentPort`（`invoke / resume / query / cancel`）编排，不耦合底层 Wire 格式。
2. **Phase 1 落地绑定（`AG-UI v2 Sub-Agent Profile`，对接存量 `uclaw v1.0.0`）：** 由 HA 侧 `adapter-subagent-agui` 直接调用 UClaw 现成的 `/ugreen/v2/assistant/threads` 与 `/ugreen/v2/assistant/ag-ui/*` UDS 接口，在适配器内收敛信封解包、影子线程隔离、差量公开上下文补齐、粘性附件清理与 SSE 终态主动断流，使 `uclaw v1.0.0` 无需重写协议栈即可完成联调上线。
3. **Phase 2 目标标准绑定（`A2A-Lite Profile`）：** 面向 UClaw 下一阶段演进及第 3 个外部专业 Agent，切换至基于官方 A2A `v1.0.1` 裁剪的 `A2A-Lite`（单套 HTTP/1.1 + JSON / SSE over UDS），原生提供客户端预生成确定性 `taskId`、必选 `x-idempotency-key`、双阶段期限头与强类型 `Artifact`，并随 UClaw 接入 [统一会话与记忆基础服务](02-session-memory-service.md) 一并退役影子线程。

---

## 2. Phase 1 协议绑定：`adapter-subagent-agui` 对接存量 `uclaw v1.0.0` 规范

### 2.1 传输路径解析、请求头与统一信封解包

1. **动态 UDS 路径解析（禁止硬编码卷号）＋ Loopback TCP 自动回落：**
   - 生产目标路径为 `${storage_path}/@uclaw/http/uclaw_serv_http.sock`（经 `/ugreen/@appstore/com.ugreen.aiconsole/config/console_config.json` 或 `/etc/sysconfig/*_serv.sh` 符号链动态读取 `.setting.storage_path`，严禁写死 `/volume1` 或 `/volume2`）；
   - **真机实测兼容（2026-11-24 `HA100-9395`）：** 当前真机 `uclaw_serv` 监听在 TCP `*:18080`、`/volume2/@uclaw/http/` 尚无 `.sock` 文件。`adapter-subagent-agui` 采取 **UDS 优先 + Loopback TCP 自动回落** 策略——当 UDS 在位且可达时优先直连 UDS，当 UDS 缺失或 `ConnectionRefused` 且配置了 `address`（如 `127.0.0.1:18080`）时自动平滑回落至 TCP。
2. **必选注入与透传请求头：**
   - `x-openid`：**仅当 `x-subject-kind == "user"` 且 `security_tier == "verified"` 时注入个人可信 `x-openid`**；由于 UClaw 私密域配置 `allow_device_public_principal = false`，`device_public` 与 `unverified_voice` 请求在 `MasterOrchestrator` 准入阶段直接拦截（`403`），绝不向 UClaw 借用或伪造个人 `x-openid`；
   - `x-specify-language`：传入规范化 `locale`（`zh-Hans` / `en` / `de`）；
   - `x-country` / `x-region`：原样透传网关注入的设备国家与地区头（缺失时部分 UClaw 管控逻辑会报 `400001`）；
   - `x-trace-id` / `traceparent`：串联跨进程日志与 Langfuse Trace。
3. **HTTP `200` 业务信封强制解包规则：**
   - 实测确认：除 `GET /ugreen/v2/assistant/ag-ui/runs/{runId}/events` 返回裸 `text/event-stream` 外，`uclaw v1.0.0` 的其余全部端点（含参数缺失、未授权、路由不存在、模型上游异常）均返回 **HTTP 状态码 `200`**，外层包裹 `{ "code": <int>, "msg": "<string>", "data": <any>, "time": <unix_ms> }`；
   - `adapter-subagent-agui` 解析 JSON 响应时必须先校验 `code == 200` 再提取 `data`；当 `code != 200` 时按确定性映射转为 `SubAgentError`：
     - `400001` → `InvalidRequest`；
     - `401001` / `403001` → `PermissionDenied`（严禁换 Agent 重试）；
     - `404001` → `TaskNotFound` / `EndpointUnavailable`；
     - `500201` 及其他 `500xxx` → `DependencyUnavailable`。

### 2.2 影子线程隔离、差量公开上下文桥接与粘性附件清理

在 Phase 1 UClaw 尚未改造内部 Drizzle `app.sqlite` 前，`adapter-subagent-agui` 通过 HA 本地 SQLite 的 `master_subagent_threads` 表（完整 DDL 见 [模块 3 §4.2](03-master-orchestrator.md#42-不可变计划64-位中断映射与独立队列-outbox-表)）维护严格的会话桥接不变量：

1. **按核验等级硬隔离的影子线程惰性创建：**
   - 查找键固定为 `(owner_id, scope_key, security_tier, sub_agent_id)`（有公共线程时 `scope_key = "thread:{thread_id}"`；无线程即时请求 `scope_key = "ephemeral:{session_id}"` 且附 30 分钟过期清理）；
   - 首次派发未命中时，调用 `POST /ugreen/v2/assistant/threads` 创建影子线程，请求体固定传：
     ```json
     {
       "thread_type": "agent",
       "title": "HA-Master Managed Session",
       "expertId": "claw"
     }
     ```
     *实机约束：`uclaw v1.0.0` 顶层主 Agent 的合法线程 `expertId` 为 `"claw"`（或 `"main"`），传入 `"main-agent"` 会被 `400001 unsupported thread expert id` 拒绝。*
   - 当用户在北向删除公共线程时，HA Master 在删除 `agent-session-service` 公共线程后，异步调用 `POST /ugreen/v2/assistant/threads/{remote_thread_id}/delete` 同步清理对应影子线程。
2. **跨 Agent 差量公开上下文补齐与重生成/删除后的影子线程轮换：**
   - 若请求归属某公共线程（`thread_id` 非空），Adapter 对比 `public_threads` 的 `(content_revision, mutation_revision)` 与本地 `master_subagent_threads` 记录的 `(synced_content_revision, synced_mutation_revision)`：
     - **破坏性变更重建（`mutation_revision > synced_mutation_revision`，即发生过原位重生成替换或消息删除）：** 由于追加前缀无法撤回已写入 UClaw 影子线程的旧消息，Adapter 先调用 `POST /ugreen/v2/assistant/threads/{old_remote_thread_id}/delete` 废弃旧影子线程（失败则入本地待清理队列），新建干净的 `remote_thread_id`，并从 `agent-session-service` 取最近有效公开问答（最多 4 轮、`<= 1,024` 字符）作为初始只读上下文种子，更新 `synced_mutation_revision = mutation_revision`；
     - **纯追加差量同步（`mutation_revision == synced_mutation_revision` 且 `content_revision > synced_content_revision`）：** 仅查询同一 `(owner_id, thread_id, security_tier)` 下 `message_seq > synced_public_message_seq` 且由**非 `uclaw` 执行方**（如 `ha`）产生的公开问答（最多 4 轮、`<= 1,024` 字符），作为受控只读前缀与当次指令一并发送；
   - 轮次终态落库后同步更新 `(synced_content_revision, synced_mutation_revision, synced_public_message_seq)`，并在指令元信息中附带未经修改的完整 `originalUtterance`。
3. **粘性附件污染防护（`attachmentAction: "clear"`）：**
   - `uclaw v1.0.0` 在 `POST /ag-ui/run` 省略 `paths` 或传 `[]` 时，会**默认继承同一线程历史轮次上传过的附件**；
   - `master_subagent_threads.has_sticky_attachments` 跟踪该影子线程是否残留粘性附件：当轮传入非空 `paths` 时置为 `1`；若当前值为 `1` 而新轮次未传附件（或客户端显式传入 `attachmentAction: "clear"`），Adapter 自动在发往 UClaw 的请求中注入 `"attachmentAction": "clear"` 并在成功后将该标志清零，防止历史选中目录误作用于后续普通提问。

### 2.3 `SubAgentPort` 操作与 `uclaw v1.0.0` 端点精确映射

| `SubAgentPort` 操作 | `uclaw v1.0.0` HTTP 方法与路径 | 请求与响应转换规则 |
| --- | --- | --- |
| `invoke` | 1. `POST /ugreen/v2/assistant/ag-ui/run`<br>2. `GET /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}/events`<br>3. `GET /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}` | 提交 `threadId = remote_thread_id`、富文本 `message.content`（保留 `UserMessageMention` 与文本）、`paths`、`attachmentAction`、`model`、`mode`（`"default" \| "yolo"`）、`think`；拿到 `data.runId` 后持久写入 `master_subtask_bindings.remote_run_id`，随即订阅 `/events` 流并在流结束时拉取一次 `/runs/{remoteRunId}` 快照确认终态或挂起载荷。 |
| `resume` | 1. `POST /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}/resume`<br>2. `GET /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}/events` | 查 `master_subtask_bindings` 还原 `(remote_run_id, remote_interrupt_id)`，按实机 OpenAPI `AgUiResumeRequest` 发送 `{ "resumes": [{ "interrupt_id": remote_interrupt_id, "payload": ... }], "always_allow_indices"?: [0..N] }`（`tool_approval` 编码为 LangGraph HITL `{ "decisions": [{ "type": "approve" \| "reject", ("message": ...)? }, ...] }`，`ask_user` 编码为扁平 `{ "<field>": <value> }`；详见 §4.1），随后订阅 `/events` 直至终态或下一次挂起。 |
| `query` | `GET /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}`<br>（文本回退：`GET /ugreen/v2/assistant/threads/{remoteThreadId}/messages?limit=10&order=desc`） | 解析 `data`（`AgUiRunSnapshot`）：将 `status`（`running \| completed \| error \| cancelled \| awaiting_approval \| ask_user \| approved`）与 `pendingInterrupts` 映射为 `SubAgentTaskSnapshot`；当终态快照未内联 `output_text` 时，按 `order=desc` 回查影子线程消息并按 `run_id` 精确匹配提取文本。 |
| `cancel` | `POST /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}/cancel`<br>（二次核查：`GET /ugreen/v2/assistant/ag-ui/runs/{remoteRunId}`） | 中止远端正在运行或挂起的 `remote_run_id` 并复查远端快照：**仅当快照确认已终态（`cancelled / completed / error`）或 `404001` 时返回已停止；若仍为 `running` 或复查失败，fail-closed 返回 `CancelPendingUnconfirmed`**，由后台巡检持续重试。 |
| 健康探针 | `GET /ugreen/v2/assistant/health` | 校验 HTTP `200` 且业务信封 `code == 200`（注意：`uclaw v1.0.0` 不提供 `/healthz` 或 `/readyz`）。 |

**Phase 1 发往 `POST /ugreen/v2/assistant/ag-ui/run` 的真实请求体示例：**

```json
{
  "threadId": "thr_uclaw_shadow_019a8c81",
  "message": {
    "role": "user",
    "content": [
      {
        "type": "mention",
        "kind": "expert",
        "id": "file-agent",
        "label": "文件管理"
      },
      {
        "type": "text",
        "text": " 把选中目录里的发票按月份归档"
      }
    ]
  },
  "paths": [
    {
      "type": "folder",
      "file_id": 10842,
      "file_name": "invoices",
      "alias": "invoices",
      "file_category": "folder",
      "size_bytes": 0,
      "folder_path": "/volume2/Downloads/invoices",
      "file_count": 28
    }
  ],
  "mode": "default",
  "think": false
}
```

### 2.4 Phase 1 四项运行期安全与可靠性适配规则

1. **SSE 终态主动断流（规避无限 `: heartbeat` 挂起）：**
   - 实机抓包证实，`uclaw v1.0.0` 的 `/runs/{runId}/events` 在推送 `RUN_FINISHED` 或 `RUN_ERROR` 事件后**不会主动关闭 TCP/UDS 流**，而是持续发送 `: heartbeat` 注释帧；
   - `adapter-subagent-agui` 一旦读到 `RUN_FINISHED`、`RUN_ERROR` 或中断挂起信号，**必须立即主动 drop SSE 响应流释放连接**，随后调用一次 `GET /ag-ui/runs/{remote_run_id}` 读取权威快照（识别 `awaiting_approval` / `ask_user` 的 `pendingInterrupts`）。
2. **双阶段超时切后台规则：**
   - 当同步等待到达 `x-interactive-deadline-unix-ms`（默认 **`45s`**，由 `[dependencies.uclaw].interactive_deadline_ms` 配置，范围 `1s–120s`，已按 `HA100-9395` 端侧 4B 推理耗时校准）而远端仍在输出进度（`status == "running"`）时：
     - 若本轮允许转后台（有公共 `thread_id` 且 `x-background-ttl-ms > 0`），Adapter 主动断开当前 SSE 读取流（**不调用 `/cancel`**，让 UClaw 内部任务继续执行），返回 `SubAgentOutcome::AcceptedBackground { sub_task_id, poll_interval_ms: 3000, background_deadline_unix_ms }` 交由 Master 后台巡检器轮询 `GET /ag-ui/runs/{remote_run_id}`；
     - 若不允许转后台（如串行前驱步骤或无 `thread_id` 即时请求，`x-background-ttl-ms == 0`），Adapter 立即调用 `POST /ag-ui/runs/{remote_run_id}/cancel` 停止远端运行并返回超时失败。
3. **同影子线程串行门禁、`clientSessionId` 精确对账与断流未知态保全（弥补存量接口无幂等键）：**
   - 实机核查确认 `uclaw v1.0.0` 尚无 `Idempotency-Key` 机制，但其 `POST /ag-ui/run` 原生将请求体中的 `clientSessionId` 持久化至 `runs.client_session_id` 并在 `AgUiRunSnapshot` 原样回显；
   - **同影子线程串行锁：** HA Master 在进程内对每个 `(owner_id, scope_key, security_tier, sub_agent_id)` 持有串行互斥锁，禁止同一影子线程并发提交两个 `POST /ag-ui/run`；
   - **请求关联与断流处置：** 每次调用 `POST /ag-ui/run` 固定传入 `"clientSessionId": "{sub_task_id}"`：
     - 若在**建立 UDS 连接或发送请求字节前**即失败（`write_started == false`），确认对端未收到字节，可在交互窗口内安全重试一次；
     - 一旦请求字节已写出（`write_started == true`）而读取响应超时或断流，**严禁在任何情况下自动重发 `POST /ag-ui/run`**（因为原请求可能仍在对端队列中准备建单，`lastRunId` 暂未变化不代表未接单）：Adapter 先经 `threads/status/query` + `GET /ag-ui/runs/{lastRunId}` 核查，**仅当快照返回的 `clientSessionId == sub_task_id` 时**才确认找回本次 `remote_run_id` 并接管订阅；否则将该子任务标记为结果未知（`TurnOutcome::Indeterminate` / `SIDE_EFFECT_UNCERTAIN`），如实提示用户核对而不重复执行文件副作用。
4. **跨步受控文件传递与零反向授权铁律：**
   - 在“查监控片段 → 存家庭相册”等串行复合场景下，HA Step 1 导出的受控片段文件由 Adapter 转为 `paths: [{ "type": "file", "file_name": "...", "folder_path": "..." }]` 传给 UClaw Step 2；
   - 无论 Phase 1 还是 Phase 2，**UClaw 返回的任何文本、工具结果或错误说明永远不能触发新增 HA 设备控制动作**。

---

## 3. Phase 2 目标标准协议：`A2A-Lite` 传输与端点规范

当 UClaw 进入 Phase 2 演进（或接入第 3 个外部专业 Agent）时，南向切换至 `adapter-subagent-a2a`，消除影子线程与无幂等键限制。

### 3.1 传输通道与必选 HTTP 请求头（含主体身份与双阶段超时合同）

- **生产通道：** Unix Domain Socket（如 `${storage_path}/@uclaw/http/uclaw.a2a.sock` 或 `/run/ugreen/subagents/uclaw.a2a.sock`，权限 `0660`）。
- **必选请求头：** 外部 Sub-Agent 缺少合法身份头或写操作幂等键时直接返回标准 HTTP `400 / 401 / 403`：

| Header | 是否必选 | 语义说明与执行约束 |
| --- | --- | --- |
| `x-subject-kind` | 必选 | 取值 `"user"`（个人账号主体）或 `"device_public"`（受限家庭公共设备主体）。私密域收到 `"device_public"` 必须直接拒绝 `403 PERMISSION_DENIED`。 |
| `x-openid` | `x-subject-kind == "user"` 时必选 | 经 `agent-gateway` 验证的个人可信身份；`device_public` 模式下**严禁借用或填入任何个人 `x-openid`**。 |
| `x-device-principal` | `x-subject-kind == "device_public"` 时必选 | 受限设备主体标识（`dev:{home_id}:{device_sn}`）。 |
| `x-speaker-verification` | 必选 | 取值 `"verified"`、`"device_bound_unverified"`、`"public_unverified"`。私密文件/相册/文档域强制要求 `"verified"`。 |
| `x-origin-device-type` | 必选 | 请求入口设备类型（`web_uliya`、`mobile_app`、`voice_panel`、`far_field_speaker`）。 |
| `x-country` / `x-region` | 可选（有则必传） | 设备国家与地区代码（如 `CN`），供外部渠道与合规策略使用。 |
| `x-session-id` | 必选 | 有公共线程时传 `thread_id`（`thr_...`）；无线程即时请求传 `ephemeral:{session_id}` 并附带 `x-ephemeral-session: true`（此时 `x-background-ttl-ms` 强制为 `0`）。 |
| `x-parent-turn-id` | 必选 | HA Master 当前顶层轮次 ID（`run_...`）；Sub-Agent Provider 凭此识别受托子任务模式（不重复写 `session_public`）。 |
| `x-idempotency-key` | `message:stream` 与 `:cancel` 必选 | 幂等提交键，格式：`{parent_turn_id}:{step_index}:{op}:{seq}`。 |
| `x-trace-id` / `traceparent` | 必选 | W3C 分布式追踪上下文。 |
| `x-interactive-deadline-unix-ms` | `message:stream` 必选 | **交互流窗口截止时间戳（毫秒，默认 45s，可配置）：** 在此期限前必须输出同步终态或发出 `AcceptedBackground` 转入后台，否则主动中止同步循环。 |
| `x-background-ttl-ms` | `message:stream` 必选 | **后台执行最大租约时长（毫秒，默认 `1800000` 即 30 分钟；禁止转后台时传 `0`）：** 一旦发出 `AcceptedBackground` 关闭 SSE 流，任务寿命改按 `accepted_at + min(x-background-ttl-ms, server_max_bg_ttl)` 与 `:cancel` 约束，**绝不被已结束的交互窗口截断**。 |

### 3.2 `A2A-Lite` 四个核心端点

| 操作对应 `SubAgentPort` | HTTP 方法与路径 | 用途 |
| --- | --- | --- |
| `invoke`（新建子任务） | `POST /a2a/v1/message:stream` | 携带预生成 `taskId` 派发子任务并建立 SSE 流（服务端终态后必须立即关闭 SSE 流）。 |
| `resume`（恢复挂起子任务） | `POST /a2a/v1/message:stream` | 携带原 `taskId` 与 `interruptId` 提交工具审批决定或动态表单回答，流式返回后续结果。 |
| `query`（查询状态/丢回执找回） | `GET /a2a/v1/tasks/{task_id}` | 查询后台长任务进度、获取后台转 `input-required` 的中断载荷，或断流后凭预生成 `task_id` 找回快照。 |
| `cancel`（取消子任务） | `POST /a2a/v1/tasks/{task_id}:cancel` | 请求中止同步执行、挂起等待或后台运行的子任务，如实返回已发生副作用摘要。 |
| 健康与就绪探针 | `GET /readyz` | 供 HA Master 启动及运行期探活。 |

---

## 4. `A2A-Lite` 载荷契约与双类型中断 Schema（对齐真实 Uliya / UClaw 模型）

### 4.1 新建与恢复请求（`POST /a2a/v1/message:stream`）

`uliyaSurface` 与 `uliya_attachment` 已严格对齐实机 OpenAPI 的 `UserMessageMention`、`mode: "default" | "yolo"`、`model`、`AttachmentRef.type` 与 `attachmentAction`：

```json
{
  "taskId": "tsk_run_019a8c90_1",
  "contextId": "thr_019a8c80",
  "message": {
    "messageId": "msg_sub_019a8c91",
    "role": "user",
    "parts": [
      {
        "kind": "text",
        "text": "把选中目录里的发票按月份归档"
      },
      {
        "kind": "data",
        "mimeType": "application/vnd.ugreen.subtask-meta+json",
        "data": {
          "schemaVersion": "1.1",
          "parentTurnId": "run_019a8c90",
          "stepIndex": 1,
          "executionMode": "single_passthrough",
          "locale": "zh-Hans",
          "timezone": "Asia/Shanghai",
          "userUtteranceProvenance": {
            "turnId": "run_019a8c90",
            "originalUtterance": "@文件管理 把选中目录里的发票按月份归档",
            "originalByteSpan": {
              "startByte": 14,
              "endByte": 56
            },
            "verbatimClauseText": "把选中目录里的发票按月份归档",
            "isCompositeSlice": false
          },
          "uliyaSurface": {
            "mentions": [
              {
                "kind": "expert",
                "id": "file-agent",
                "label": "文件管理"
              }
            ],
            "experts": [],
            "skills": [],
            "model": null,
            "mode": "default",
            "think": false,
            "attachmentAction": null
          },
          "resumeBinding": null
        }
      },
      {
        "kind": "data",
        "mimeType": "application/vnd.ugreen.resource-refs+json",
        "data": {
          "items": [
            {
              "refId": "ref_att_01",
              "refType": "uliya_attachment",
              "source": "client_selection",
              "attachment": {
                "type": "folder",
                "file_id": 10842,
                "file_name": "invoices",
                "alias": "invoices",
                "file_category": "folder",
                "size_bytes": 0,
                "folder_path": "/volume2/Downloads/invoices",
                "file_count": 28
              }
            }
          ]
        }
      }
    ]
  }
}
```

**`resumeBinding` 双类型恢复载荷（Phase 2 `A2A-Lite` 统一语义，与 Phase 1 实机 `uclaw v1.0.0` 线协议转换如下）：**

- **Phase 2 `A2A-Lite`（目标态，及 HA 北向外部恢复载荷）：**
  - 工具高风险审批（`reason == "tool_approval"`）：
    ```json
    {
      "interruptId": "int_019a8c98",
      "payload": {
        "kind": "approval",
        "decision": "approve"
      }
    }
    ```
    *`decision` 枚举固定为 `"approve" | "reject" | "always_approve"`（`"always_approve"` 由 UClaw 自行持久化至其 `permission_rules` 表）。*
  - 动态表单追问（`reason == "ask_user"`）：
    ```json
    {
      "interruptId": "int_019a8c99",
      "payload": {
        "kind": "answers",
        "answers": {
          "monthBasis": "invoice_date",
          "includeSubfolders": true
        }
      }
    }
    ```
- **Phase 1 南向适配（`adapter-subagent-agui` -> 实机 `uclaw v1.0.0` `POST /ugreen/v2/assistant/ag-ui/runs/{runId}/resume`）：**
  - 按实机 OpenAPI `AgUiResumeRequest` 编码 `resumes: [{ "interrupt_id": "<remote_id>", "payload": ... }]` 与可选顶层 `always_allow_indices`；
  - `tool_approval` 按 LangGraph HITL 规范映射为 `payload: { "decisions": [{ "type": "approve" | "reject", ("message": ...)? }, ...] }`（数组长度与 `actionRequests` 对齐），`"always_approve"` 同步填充 `always_allow_indices: [0..N]`；
  - `ask_user` 映射为扁平键值对象 `payload: { "<field>": <value>, ... }`。

### 4.2 受控对象引用与跨步产物（`ResourceRef` 与 `Artifact`）

| `refType` / `artifactType` | 生产方 | 消费方 | 必选结构字段与安全约束 |
| --- | --- | --- | --- |
| `uliya_attachment` | Uliya 客户端（经 Master 无损转换） | UClaw | 完整保留 OpenAPI `AttachmentRef`（`type`、`file_id`、`file_name`、`alias`、`file_category`、`size_bytes`、`folder_path`、`file_count`）；消费方按 `x-openid` 校验文件 ACL。 |
| `surveillance_clip` | HA Sub-Agent | UClaw | `clipId`、`cameraId`、`startTimeUnixMs`、`endTimeUnixMs`、`exportPath`；Phase 1 映射为文件 `AttachmentRef`，Phase 2 原生传递。 |
| `photo_album` | Uliya / UClaw | UClaw / HA | `albumId`、`albumName`、`itemCount`。 |
| `media_playable` | UClaw / HA | HA / UClaw | `mediaType` (`music \| movie`)、`itemId`、`title`。 |
| `partial_declined` | 任一外部 Sub-Agent | HA Master | `{ "reason": "domain_mismatch \| unsupported_capability", "diagnosticCode": "..." }`。**安全铁律：仅作为局部未受理诊断回执，Master 严禁根据外部返回的任何文本或字段自动追加 HA 设备操作。** |

### 4.3 SSE 事件、双类型挂起载荷与后台长任务快照

`POST /a2a/v1/message:stream` 输出 `status-update` 与 `artifact-update` 事件（`final: true` 发出后服务端必须立即关闭连接，不得继续发 `: heartbeat`）：

1. **工具审批或动态表单挂起（`state = "input-required"`, `final = true`）：** `application/vnd.ugreen.interrupt+json` 统一覆盖 UClaw 真实存在的两类中断：
   ```json
   {
     "interruptId": "int_019a8c98",
     "reason": "tool_approval",
     "expiresAtUnixMs": 1794801600000,
     "toolApproval": {
       "actionRequests": [
         {
           "name": "fs.move_batch",
           "args": { "count": 28, "destination": "/volume2/Archive/2026" },
           "description": "批量移动 28 个发票文件"
         }
       ],
       "permissionRule": "fs.move_batch:/volume2/Downloads/*"
     },
     "askUser": null
   }
   ```
   当 `reason == "ask_user"` 时，`askUser` 填充 `{ "prompt": "...", "submitLabel": "确认", "fields": [ /* DynamicFormField: text | radio | checkbox | file */ ] }`。
2. **转入分钟级后台长任务（`state = "working"` + `acceptedBackground = true`, `final = true`）：** 携带 `{ "acceptedBackground": true, "estimatedSeconds": 180, "pollIntervalMs": 3000, "backgroundDeadlineUnixMs": 1794792003000 }`。
3. **查询与后台转待确认快照（`GET /a2a/v1/tasks/{task_id}`）：** 当后台任务扫描完毕转入 `status.state = "input-required"` 时，返回的 `status.message.parts` 必须完整携带上述 `application/vnd.ugreen.interrupt+json` 数据块，供 HA Master 巡检器落盘 64 位 hex `public_interrupt_id` 绑定并经 `master_outbox_notices` 发布确认卡。

---

## 5. 幂等去重与丢回执恢复状态机

1. **Phase 2 原生幂等校验（`A2A-Lite`）：**
   - Sub-Agent 记录 `(principal_id, idempotency_key) -> (task_id, request_sha256, task_state)`（保留 >= 24 小时）：同键同指纹在 `working` 时重连事件流（不二次启动 Agent loop），已终态时直接重放结果；同键异指纹返回 `409 Conflict`；
   - HA Master 断流恢复时以原预生成 `taskId` 调 `GET /a2a/v1/tasks/{task_id}`：`404` 时带原 `idempotency_key` 重发一次，非 `404` 直接采纳对端状态。
2. **Phase 1 存量适配防重保护（`AG-UI v2`）：**
   - 已拿到 `remote_run_id` 后断流：直接调用 `GET /ugreen/v2/assistant/ag-ui/runs/{remote_run_id}` 读取快照恢复，零重发；
   - 请求写出后未拿到 `remote_run_id` 即断流：按 §2.4 第 3 条通过串行门禁与 `snapshot.clientSessionId == sub_task_id` 精确认领已建单任务；未确认归属时保持 `Indeterminate` 结果未知态，绝不基于 `lastRunId` 未变化而重发。
3. **`interruptId` 单次消费保护：** 同一 `interruptId` 仅允许一次成功 `resume`；重复提交相同回答返回首次结果，提交冲突回答返回 `409` / `stale_interrupt`。

---

## 6. HA Master 侧配置装配与内部 `SubAgentPort`（与代码基线对齐）

> **当前实现与真机验证状态（2026-11-24）：** Phase 1 `adapter-subagent-agui` 已在 `HA100-9395` 真机旁路打通流式透传、主动断流（规避 `: heartbeat`）、`[Prior thread context]` 跨 Agent 桥接、复合单轮协同与影子树级联删除，并已支持 UDS 优先 + Loopback TCP 自动回落与 `45s` 可配置交互窗口。待联合 UClaw/AIconsole 推进的 3 项真机收口：① 修复 `file-agent` 委派报 `aiconsole_serv` `slot 6 out of range [0,6)`；② 补齐生产 UDS `uclaw_serv_http.sock` 并评估影子树跳过 `+1.6s` 重复 `domain-llm`；③ 补测真机 `tool_approval / ask_user / paths / background` 及 `surveillance_clip` 导出。

### 6.1 生产配置入口（`config/ha_agent.toml`，对齐 `homeagentd::config`）

当前主干将统一会话服务与外部 UClaw Sub-Agent 统一收敛在 `config/ha_agent.toml` 的 `[dependencies.*]` 配置段（A35 默认 `enabled = false`，零副作用；A36/A37 开启）：

```toml
# A36/A37 融合机型在 config/ha_agent.toml 中启用（A35 保持 enabled = false）
[dependencies.session_service]
enabled = true
# 省略 socket 时自动读取 console_config 中的 .setting.storage_path；或显式指定受管 UDS 路径
socket = "/run/ugreen/session/ha.sock"
console_config = "/ugreen/@appstore/com.ugreen.aiconsole/config/console_config.json"
timeout_ms = 2000

[dependencies.uclaw]
enabled = true
# 自动优先探测 ${storage_path}/@uclaw/http/uclaw_serv_http.sock；若当前真机尚未开放 UDS，则自动回落至 address
address = "127.0.0.1:18080"
console_config = "/ugreen/@appstore/com.ugreen.aiconsole/config/console_config.json"
shadow_expert_id = "claw"
connect_timeout_ms = 3000
rpc_timeout_ms = 120000
interactive_deadline_ms = 45000
```

*Phase 2 扩展说明：当引入 `adapter-subagent-a2a`（`a2a_lite_v1`）及第 3 个外部 Sub-Agent 时，在 `homeagentd::config` 扩展 `protocol = "agui_v2" | "a2a_lite_v1"` 与多 Sub-Agent 注册列表（`owned_domains` 与内置 7 个专家标识 `claw / main / file-agent / photo-agent / media-agent / document-agent / knowledge-agent / security-monitor-agent` 保持不变）。*

### 6.2 HA Runtime 内部端口定义（`homeagent-runtime/src/master/port.rs`）

进程内 `HaDomainSubAgent`、Phase 1 `AgUiSubAgentAdapter` 与 Phase 2 `A2aLiteSubAgentAdapter` 统一实现同一领域接口：

```rust
#[async_trait]
pub trait SubAgentPort: Send + Sync {
    fn id(&self) -> &SubAgentId;

    fn allows_device_public_principal(&self) -> bool { false }
    fn requires_verified_speaker(&self) -> bool { true }

    async fn pending_interaction(
        &self,
        _request: &TurnRequest,
    ) -> Result<Option<AskUserInterrupt>, TurnRunError> { Ok(None) }

    async fn validate_clarification_answer(
        &self,
        _request: &TurnRequest,
    ) -> Result<(), TurnRunError> { Err(TurnRunError::InvalidClarification) }

    async fn cancel_pending(
        &self,
        _request: &TurnRequest,
        _interrupt_id: &str,
    ) -> Result<(), TurnRunError> { Err(TurnRunError::InvalidClarification) }

    async fn invoke(
        &self,
        request: SubAgentInvokeRequest,
        control: &TurnControl,
        events: &dyn TurnProgressSink,
    ) -> Result<SubAgentInvocationOutcome, TurnRunError>;

    async fn resume(
        &self,
        request: SubAgentResumeRequest,
        control: &TurnControl,
        events: &dyn TurnProgressSink,
    ) -> Result<SubAgentInvocationOutcome, TurnRunError>;

    async fn query(
        &self,
        sub_task_id: &SubTaskId,
        request: &TurnRequest,
        control: &TurnControl,
    ) -> Result<SubAgentTaskSnapshot, SubAgentError>;

    async fn cancel(
        &self,
        sub_task_id: &SubTaskId,
        request: &TurnRequest,
        control: &TurnControl,
    ) -> Result<SubAgentCancelReceipt, SubAgentError>;

    async fn delete_shadow_thread(
        &self,
        _owner_id: &str,
        _thread_id: &ThreadId,
        _security_tier: SecurityTier,
    ) -> Result<(), SubAgentError> { Ok(()) }

    async fn delete_remote_shadow_thread(
        &self,
        _owner_id: &str,
        _remote_thread_id: &str,
    ) -> Result<(), SubAgentError> { Ok(()) }
}
```

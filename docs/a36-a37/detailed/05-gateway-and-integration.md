# 模块 5：Gateway、客户端与 UClaw 接入集成详细设计

> [!NOTE]
> **方案演进提示**：最新独立主控 `ug-master-agent` 详细设计、三路线对比与 HA100 真机压测见 [`master-agent/`](master-agent/README.md) 及原型 [`../poc/master-agent/`](../poc/master-agent/README.md)；本文保留原 v7.4 进程内方案供顶层文档兼容对照。

**对应总纲：** [Spec](../SPEC.md) §4–§6 · [Design](../DESIGN.md) §1.4、§5、§6 · **基准分支：** `agent-gateway` `origin/release_A35_20261130` (`092ce76c`) · **涉及团队：** `agent-gateway`（Go）、UClaw（TypeScript）、Uliya 前端与语音客户端、测试团队。

## 1. `agent-gateway` 路由分流设计

### 1.1 现状核查与组路由拆分

核查 `agent-gateway` 的 `internal/controller/http/default_operations.go` 与 `HA100-9395` 实机 `uclaw v1.0.0` `/api/openapi.json`（共 30 个路由）可知：网关当前将所有北向操作默认设为 `AgentFrom: "default"`，且部分预设路径（如 `/healthz`、`/skills`）与 `uclaw v1.0.0` 真实暴露路径（`/health`、`/skills/builtin`）存在出入。在 A36/A37 上，网关不引入意图路由或任务图状态机，仅按职责拆分为两个静态上游组并校准真实路径：

| 北向接口组 | 包含的具体路径 / 服务 | A35 目标 | AI NAS 目标 | A36/A37 融合目标 |
| --- | --- | --- | --- | --- |
| **组 A：对话执行与会话组** | • `POST /ag-ui/run`（含内联 `regenerateOf`）、`GET /ag-ui/runs/{id}`、`/events`、`/cancel`、`/resume`<br>• `/ag-ui/threads/*`（含 `/regenerate`）、`/threads`、`/threads/{id}/*`<br>• 语音桥接 `VoiceBridgeService` / `ConversationService` | `ha-agent` | `uclaw` | **`ha-agent`（HA Master）** |
| **组 B：技能、能力与外部渠道管控组** | • **`uclaw v1.0.0` 已实现路径：** `GET /health`、`GET /skills/builtin`（在 `default_operations.go` 补注册）、`GET /capabilities`、`/im/connections*`<br>• **前向兼容预留路径：** `/experts*`、`/skills`、`/skills/categories`、`/agent-models`、`/im/providers*` | 不启用 | `uclaw` | **`uclaw`（直连管理接口）** |
| **健康聚合探针** | `GET /ugreen/v1/agent-gateway/healthz` | `ha-agent` (`/readyz`) | `uclaw` (`/ugreen/v2/assistant/health`) | **聚合检查 `ha-agent` `/readyz` 与 `uclaw` `/ugreen/v2/assistant/health`（`code == 200`）** |

### 1.2 请求体无损透传、地域头保障与外部渠道入站对齐

1. **富文本与表面字段无损转发：** `agent-gateway/internal/infra/http/adapter.go` 转发组 A 请求至 `ha-agent` 时，必须原样保留客户端提交的富文本 `message.content`（含 `UserMessageMention`）、`paths`（`AttachmentRef` 对象数组，含 `type`、`file_id`、`folder_path` 等全部属性）、`attachmentAction`、`experts`、`skills`、`model`、`mode`（`"default" | "yolo"`）、`think`、`regenerateOf` 以及 `/resume` 的完整 `payload`（含 `approval` 与动态表单 `answers`），禁止裁剪扩展字段。
2. **`x-country` 地域头可靠注入：** 实测 `uclaw v1.0.0` 的 `/im/connections*` 强制要求非空 `x-country` 请求头（缺失返回 `400001`）。网关除调用 `util.ApplyDeviceLocationHeaders`（`common/util/http.go:58`）注入设备国家码外，当本机国家模块尚未初始化返回空串时，允许在 `isSafeForwardHeader`（`operation.go:937`）中透传受信任客户端传入的 `x-country` / `x-region`（或按系统默认区域兜底），确保组 B 与 HA Master 南向调用稳定通过。
3. **语音结束消息广播：** `internal/service/dialog.go` 在语音轮次结束广播近期消息时，统一向 `ha-agent` 查询对应主体的语音线程消息（底层读取 `agent-session-service` 的 `session_public`）。
4. **外部 IM 渠道（钉钉/微信）入站消息：** 在 A36/A37 上，IM 扫码与连接配置走组 B 直连 `uclaw`；收到已绑定账号用户的 IM 对话消息时，经网关内部入口转发至 HA Master `/ag-ui/run`（注入绑定账号的可信 `x-openid`），支持跨 Agent 指令并统一记入 `session_public`。

---

## 2. 语音入口身份模型、核验等级线程隔离与隐私门禁

核查 `agent-gateway` `092ce76c` 的 `internal/service/voice_bridge.go` 可知两项关键基线事实：（1）`ownerForTranscript`（第 635 行）在 `ev.UID <= 0` 时返回 `ErrUnauthorized`；（2）`voiceThreadKey`（第 1164 行）仅按 `(OwnerUID, DeviceType, SN)` 分区，未区分说话人核验等级——若主人经声纹核验查询过私人文档写入同一语音线程，随后访客未核验说“刚才说了什么”，HA 会从同一 `session_public` 转述私人内容。

为此，A36/A37 对网关语音线程键、会话服务 `security_tier` 与 Master 恢复/派发执行**全链路核验等级硬隔离**：

| 语音/客户端场景 | `agent-gateway` 鉴权、线程键与注入头 | `agent-session-service` 存储与读取隔离 | Master 缓存、挂起恢复与派发门禁 |
| --- | --- | --- | --- |
| **1. 已核验个人身份**<br>（已登录 Uliya/App，或声纹匹配到具体成员 `UID > 0`） | `VoiceThreadKey` 带 `VerificationTier="verified"`；注入：<br>`x-subject-kind: user`<br>`x-openid: <personal_openid>`<br>`x-speaker-verification: verified` | `owner_id = usr:{id}`，绑定 `security_tier = 'verified'` 线程；可读写个人会话、个人记忆与家庭记忆。 | 允许派发 HA 授权域 ＋ UClaw 个人文件/相册/文档域（远场音箱对敏感长文件名仅播报统计摘要）。 |
| **2. 设备绑定账号但未核验说话人**<br>（沿用设备绑定 `UID > 0`，但公共唤醒未过声纹核验） | **扩展 `voiceThreadKey` 加入 `VerificationTier="unverified"`**，解析到**独立的未核验语音 `thread_id`**（绝不复用主人的 `verified` 语音线程）；注入：<br>`x-subject-kind: user`<br>`x-openid: <bound_openid>`<br>`x-speaker-verification: device_bound_unverified` | `owner_id = usr:{bound_id}`，强制锁定 `security_tier = 'unverified_voice'`：**服务端拒绝（`403`）读取任何 `'verified'` 线程消息、个人级 `shared_memories (scope_type='user')` 及 `private_memories`**，仅可访问本未核验线程与 `home` 记忆。 | **本地 `AgUiRunRepository`、`ActiveRunRegistry`、内存缓存与挂起表全部按 `security_tier` 硬隔离：** 未核验调用方无法读取主人的 `verified` 对话历史与挂起项，即便持有主人的 `runId`，访问 `/runs/{id}` 快照、`/events` SSE 回放、`/cancel` 取消或 `/resume` 恢复也全部被 `403` 拦截；同时派发前拦截一切 UClaw 私密域子任务。 |
| **3. 零账号绑定的家庭公共设备模式**<br>（若开放 `ev.UID == 0` 公共唤醒且带可信硬件 `OriginDeviceSN`） | 扩展 `ownerForTranscript` 签发受限设备主体（独立 `device_public` 线程键）：<br>`x-subject-kind: device_public`<br>`x-device-principal: dev:{home_id}:{sn}`<br>`x-speaker-verification: public_unverified`<br>（**严禁注入任何个人 `x-openid`**） | `owner_id = dev:{home_id}:{sn}`，锁定 `security_tier = 'device_public'`；仅访问该设备公共线程与 `scope_type='home'` 记忆，物理隔离所有 `usr:*` 数据。 | 仅允许 HA 公共家居控制；Master 与 `A2A-Lite` 双重拦截一切向 UClaw 私密域的派发（`allow_device_public_principal = false`）。 |

---

## 3. 后台长任务（`AcceptedBackground`）独立队列 Outbox 投递与续接 Run 恢复

针对超过同步交互窗口转入后台的 UClaw 子任务，同时解决三项可靠性与现有代码合同对齐问题：（1）**使用按 `notice_id` 独立排队的 `master_outbox_notices` 表，防止前序确认卡迟到 ACK 误把后续终态通知标为已发布**；（2）**将外部任意格式 `remote_interrupt_id` 映射为北向 64 位十六进制 `public_interrupt_id`，满足 `ClarificationAnswer::new` 强校验**；（3）**铸造 `AwaitingApproval` 态的 `continuation_run_id`，满足 `resume.rs:337` 状态门禁并保持原 `run_A` 唯一终态**。

完整状态迁移与持久投递机制如下：

```text
invoke 返回 AcceptedBackground（仅限携带非空 thread_id 的请求；无 thread_id 请求强制 x-background-ttl-ms=0）
   │  落盘 master_subtask_bindings (binding_state = 'background_working', background_deadline_ms)
   │  初始北向 run_A 正常发出 RUN_FINISHED (Completed) 收口，保持唯一终态不可逆
   ▼
后台工作协程双路扫描：
 [路 1：状态巡检] 扫描 binding_state IN ('background_working', 'cancel_pending') 调用 SubAgentPort::query
                 （Phase 1 查 GET /ag-ui/runs/{remote_run_id}；Phase 2 查 GET /a2a/v1/tasks/{sub_task_id}）
   │
   ├──► 分支 A1：远端已自然进入终态 (completed | error/failed | cancelled/canceled)
   │       在【同一个 HA 本地 SQLite 事务】内：
   │       • 更新 master_subtask_bindings.binding_state 为 'consumed' / 'canceled' / 'expired'；
   │       • 向独立队列表 master_outbox_notices 追加新行（notice_id = '{sub_task_id}:terminal'，
   │         ON CONFLICT DO NOTHING，published_at_ms = NULL），绝不覆写任何尚未确认的前序中断通知行。
   │
   ├──► 分支 A2：远端仍在运行但已超出 background_deadline_ms（或处于 'cancel_pending' 待停止确认）
   │       • 先主动调用 SubAgentPort::cancel 请求停止远端任务（严禁只把本地标为 expired 而放任远端继续修改文件）；
   │       • 若远端确认已停止（canceled / already_completed）：同分支 A1 事务更新为 'expired' 并入队真实进度摘要；
   │       • 若取消暂未确认或通信超时：保持/置为 binding_state = 'cancel_pending' 继续纳入巡检与用户取消范围；
   │         超出最大取消重试预算仍不可达时，落盘结果未知告警通知（如实说明已完成部分或需人工核对）。
   │
   └──► 分支 B：远端进入待审批/澄清态 (awaiting_approval / ask_user 或 status.state == 'input-required')
           在【同一个 HA 本地 SQLite 事务】内：
           • 提取挂起提示文本及中断载荷（获取南向 remote_interrupt_id 与 tool_approval / ask_user 表单定义），
             确定性派生 64 位小写 hex 北向 Token public_interrupt_id；
           • 在本地 AgUiRunRepository 新注册续接运行 continuation_run_id（绑定相同 owner_id 与 security_tier，
             初始状态 AgUiRunStatus::AwaitingApproval，save_resume_context 绑定 (sub_task_id, public_interrupt_id, thread_id)）；
           • 更新 master_subtask_bindings：binding_state = 'awaiting_input'、public_interrupt_id、
             remote_interrupt_id、northbound_run_id = continuation_run_id；
           • 向独立队列表 master_outbox_notices 追加新行（notice_id = '{sub_task_id}:interrupt:{public_interrupt_id}'，
             卡片携带 runId = continuation_run_id 与 64 位 hex interruptId = public_interrupt_id，published_at_ms = NULL）。
   │
   ▼
 [路 2：独立队列 Outbox 投递] 扫描 master_outbox_notices WHERE published_at_ms IS NULL
   • 按 notice_id 逐条向 agent-session-service 的 session_public 发布消息（以 notice_id 作服务端幂等键）；
   • 收到 200 OK 后仅执行 UPDATE master_outbox_notices SET published_at_ms = now WHERE notice_id = ?1 AND published_at_ms IS NULL
     （即使确认卡 A 的成功响应在任务已被用户恢复并写入终态通知 B 后才迟到返回，也只确认 A 行，B 行继续正常投递）；
   • 恢复通路：
     - Uliya 点击确认卡调用 POST /ag-ui/runs/{continuation_run_id}/resume（携带 64 位 hex public_interrupt_id 与 approval / answers 载荷） ─►
       通过 64 位 hex 格式校验及 resume.rs 的 AwaitingApproval + security_tier 门禁 ─►
       Master 查表还原为 (remote_run_id, remote_interrupt_id) 调用 SubAgentPort::resume 恢复 sub_task_id；
     - 若用户同核验等级下直接发送新消息回答，Stage 0 恢复 sub_task_id 的同一本地事务将未使用的 continuation_run_id 置为 Cancelled。
```

运行期间，若用户点击取消或说出“取消刚才的照片整理”，Master 定位会话内 `background_working` 或 `awaiting_input` 绑定，调用 `SubAgentPort::cancel`（Phase 1 对应 `POST /ag-ui/runs/{remote_run_id}/cancel`；Phase 2 对应 `POST /a2a/v1/tasks/{sub_task_id}:cancel`）并如实写回已停止与已完成部分摘要。

---

## 4. 实机部署治理与 UClaw 两阶段接入清单（含 `HA100-9395` 核查基线）

### 4.1 目标设备部署与运行环境强约束（Phase 1 必检项）

结合 `HA100-9395`（“栋哥工位”）实机排障结论，所有联调与生产设备必须满足以下三项运行契约：

1. **严禁以 `root` 手动裸跑 `./uclaw server`（同时破坏 SQLite 权限与 `aiconsole_serv` Peer 鉴权）：**
   - 固件标准服务 `/lib/systemd/system/uclaw_serv.service` 通过 `/etc/sysconfig/uclaw_serv.sh` 以专用账户 `uclaw (uid=995)` 运行；
   - 实机验证确认：若人工以 `root (uid=0)` 执行 `./uclaw server`，既会将 `${storage_path}/@uclaw/data/app.sqlite` 与 `http` 目录改写为 `root:root`（导致受管服务报 `SQLITE_READONLY_DIRECTORY` 崩溃循环），又会触发 `aiconsole_serv`（`/var/run/ugreen.aiconsole.public.sock` `openapi_auth.go:33`）的 `SO_PEERCRED` 拦截（拒绝 `uid=0` 返回 `unix_peer_not_authorized`，引发 `RUN_ERROR 500201`）；
   - 恢复属主并通过 `systemctl start uclaw_serv.service` 以 `uclaw (uid=995)` 运行后，默认即直连 `aiconsole_serv` 正常完成推理，无需额外 `.env` 配置（仅在完全不部署 `aiconsole_serv` 的纯 HTTP 推理环境才按需配置 `AICONSOLE_OPENAI_HTTP_BASE_URL`）。
2. **动态解析存储卷路径与 `ug-agent-sessiond` 三路 Socket 权限收敛（禁止写死 `/volume1`）：**
   - `ha_agent`、`ug-agent-sessiond` 与部署脚本一律从 `/ugreen/@appstore/com.ugreen.aiconsole/config/console_config.json`（或实际挂载卷下的对应配置）读取 `.setting.storage_path`（如 `HA100-9395` 实机为 `/volume2`）拼装数据库与 Socket 路径；
   - `ug_agent_session_serv.service` 需早于 `ha_agent` 与 `uclaw_serv.service` 启动，配置 `--public-writer=ha`、`admin.sock (0600)` 及对应服务账户的 `--ha-peer-uid / --uclaw-peer-uid / --admin-peer-uid` 内核 `SO_PEERCRED` 鉴权白名单。

### 4.2 UClaw 侧两阶段演进边界

1. **Phase 1（零核心代码大改，立即可联调）：**
   - 保持 `uclaw v1.0.0` 现有单文件包、内置 7 个子 Agent、本地 `app.sqlite` 与 `kruntime` `MEMORY.md` 虚拟盘不变；
   - 完成 4.1 节受管服务权限收敛与推理环境变量注入后，直接通过现成 UDS `AG-UI v2` 接口接入 HA Master 的 `adapter-subagent-agui`。
2. **Phase 2（标准协议与统一存储并轨）：**
   - **入站 `A2A-Lite` Server Adapter：** 监听 UDS 暴露 `POST /a2a/v1/message:stream`、`GET /a2a/v1/tasks/{id}`、`POST /a2a/v1/tasks/{id}:cancel`、`GET /readyz`，支持 `x-idempotency-key` 去重与双阶段期限控制；
   - **出站 `SessionMemoryProvider`（对接 `ug-agent-sessiond`）：** 按 [模块 2 §4.2](02-session-memory-service.md#42-phase-2uclaw-适配-sessionmemoryprovider-改造指引) 解耦 `thread_message_projections` 并将 `kruntime` `model.before / model.after` 虚拟文件记忆钩子映射至 `/v1/views/turn-context` 与 `/v1/memories/*`。

---

## 5. 分阶段联调里程碑与专项回归矩阵

| 里程碑 | 联调范围 | 当前状态（2026-11-24 真机验证更新） | 关键通过判据（含实机差异与代码审查必测项） |
| --- | --- | --- | --- |
| **M1：统一会话底座与北向/南向契约单测 + 真机旁路 POC** | `ug-agent-sessiond`（HA 率先接入）＋ HA `MasterOrchestrator`（`NluBoundaryMasterRouter`）＋ `adapter-store-session` & `adapter-subagent-agui` | **已完成并通过全量门禁与 `HA100-9395` 真机旁路验证**（`agent-session-service` + `ha_agent-a36-dev` 3,264 Rust tests & 368 script tests；真机验证纯 HA `78ms` 路由/`353ms` 端到端、域外直转 UClaw、无锚点跨 Agent 复合、否定防误控、跨 Agent 上下文桥接与影子树删除） | 1. 验证 `ug-agent-sessiond` 的 `agent_private/ha`、`device_public`、`unverified_voice` `403` 硬隔离、`SO_PEERCRED` 与 `admin.sock`；<br>2. 验证 `GET /v1/threads/{id}/messages` 排序、内联 `regenerateOf` 两阶段 CAS 重生成、`POST /notices` 与 `contentRevision` 失效；<br>3. 验证 `adapter-subagent-agui` UDS 优先 + Loopback TCP 自动回落、信封解包、LangGraph HITL `/resume`、无限 `: heartbeat` 主动断流、粘性附件清理、`clientSessionId` 断流对账与 `fail-closed cancel`。 |
| **M2：实机单域双快路径打通（Phase 1）** | `HA100-9395` / A36 实机：`agent-gateway` 组 A/B 分流 ＋ HA Master ＋ 存量 `uclaw v1.0.0` | **待启动**（前置依赖 `agent-gateway` 改造与 `ug-agent-sessiond` 打包部署） | 1. 验证 `FastPathGuard` + `Primary NLU`：“下一首”“暂停”“关客厅灯”零额外路由调用，A35 全量门禁通过；<br>2. 验证富文本 `UserMessageMention`（`@文件管理`）、`mode: "default" \| "yolo"`、`AttachmentRef`（含 `type`）无损透传，组 B `/health`、`/skills/builtin`、带 `x-country` 的 `/im/connections` 正常返回 `200`；<br>3. 验证 `device_bound_unverified` 持有主人的 `verified` `runId` 调用 `/runs/{id}`、`/events`、`/cancel`、`/resume` 全部返回 `403`。 |
| **M3：跨 Agent 复合、双类型中断恢复与长任务（Phase 1）** | `MasterRouter`（含 [模块 6](06-master-router-eval-and-contract.md) 路由评测）＋ 有界编排 ＋ `tool_approval / ask_user` 恢复 ＋ `master_outbox_notices` | **底座就绪，待算法路由评测优化 + `HA100-9395` 真机联调 + 监控 `Artifact` 导出接通** | 1. 验证 `"整理   发票，关书房灯"` 经 `OffsetMap` 还原的 `originalByteSpan` 精确对齐，且“整理发票，**不要**关书房灯”与条件句确定性拦截；<br>2. 验证真机 UClaw `tool_approval`（`approve / reject / always_approve`）与多字段动态表单 `ask_user` 经 64 位 hex `public_interrupt_id` 和 `continuation_run_id` 正常恢复，确认卡 A 迟到 ACK 不漏发终态通知 B；<br>3. 验证同一会话先控灯再对 UClaw 追问时差量公开上下文正常衔接，多挂起项并存时新话题正常放行。 |
| **M4：A36/A37 压测门禁与 Phase 2 标准并轨** | A36/A37 实机压测 ＋ Phase 2 UClaw `A2A-Lite` & `SessionMemoryProvider` 接入回归 | **待 M2/M3 达标后进入** | 1. UClaw 后台跑相册/文件长任务期间，远场语音控灯 P95 时延达标；异常断流、强杀与重启零重复移动文件、零双写本地库分叉；<br>2. Phase 2 切换 `protocol = "a2a_lite_v1"` 且 UClaw 对接 `ug-agent-sessiond` 后，退役影子线程，`MasterOrchestrator` 与客户端表现保持一致。 |

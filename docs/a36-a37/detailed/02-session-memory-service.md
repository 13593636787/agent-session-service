# 模块 2：独立统一会话与记忆基础服务详细设计

> [!NOTE]
> **方案演进提示**：最新独立主控 `ug-master-agent` 详细设计、三路线对比与 HA100 真机压测见 [`master-agent/`](master-agent/README.md) 及原型 [`../poc/master-agent/`](../poc/master-agent/README.md)；本文保留原 v7.4 进程内方案供顶层文档兼容对照。

**对应总纲：** [Spec](../SPEC.md) R7–R10 · [Design](../DESIGN.md) §3 · **涉及团队：** 基础服务团队（新建独立仓）、HA（Rust Provider）、UClaw（TypeScript Provider）。

## 1. 仓库形态、技术选型与部署边界

### 1.1 为什么新建独立仓库 `agent-session-service`

建议在 `ugos-pro/service/agent-session-service` 新建独立仓库，编译单机守护进程 `ug-agent-sessiond`：

1. **产品线依赖解耦：** AI NAS 仅部署 UClaw，不部署 `ha_agent`；A35 仅部署 `ha_agent` 本地 SQLite 模式，不部署外部会话服务；A36/A37 同时部署两者与本服务。独立建仓使 AI NAS 无需打包 HA 组件，HA 的 A35 交付也不受跨 Agent 存储演进阻塞。
2. **技术栈选型（推荐 Rust + SQLite WAL + UDS HTTP/JSON）：**
   - **资源占用：** Rust 单静态二进制常驻内存 `< 5 MB`、无 GC 停顿，符合 NAS/HA100 端侧资源预算；
   - **成熟代码复用：** 可直接抽离复用 `ha_agent` 现有 `adapter-store-sqlite` 已过生产验证的 **1 写连接 + N 读连接池、WAL 模式、游标分页与 CAS 事务**代码；
   - **多语言零摩擦接入：** 对外监听 Unix Domain Socket 提供标准 HTTP/1.1 + JSON 接口。Rust（`hyper` UDS）与 TypeScript（Node `undici` / Bun `fetch` `unix` 选项）均可原生直连，免维护跨语言 Protobuf 编译链。
3. **固件与数据路径约束：**
   - 服务由固件 / AI Console 标准受管 unit（`ug_agent_session_serv.service`）拉起，启动顺序位于 `ha_agent` 之前（Phase 2 UClaw 接入后同样位于 `uclaw` 之前）；
   - 数据库文件路径动态读取 `/ugreen/@appstore/com.ugreen.aiconsole/config/console_config.json` 的 `.setting.storage_path`，落盘于 `${storage_path}/@aiconsole/session_memory/session_memory.db`（权限 `0600`，禁止硬编码 `/volume1` 或 `/volume2`）。
4. **分阶段落地策略（先行规划统一底座、HA 率先接入、UClaw 后续演进）：**
   - `ug-agent-sessiond` 的四分区物理模型与 UDS 接口按全机多 Agent 终态一次性规划到位；
   - **Phase 1 先支撑 `ha_agent`**：由 HA Master 写入全机权威 `session_public`（含单域 HA、单域 UClaw 与复合轮次）及 `shared_memories`，`HaDomainSubAgent` 写入 `agent_private/ha`；UClaw 暂保内部 Drizzle `app.sqlite` 与虚拟盘 `MEMORY.md` 不变；
   - **Phase 2 UClaw 适配并轨**：待 UClaw 排期解耦会话投影与虚拟盘记忆钩子后，直接接入已就绪的 `/run/ugreen/session/uclaw.sock`。

### 1.2 调用方 Agent 鉴权、三路 UDS 隔离与请求主体（`Principal`）双层隔离

基础服务同时校验**“谁在调用（内核对端 UID + 监听 Socket 绑定的 Agent 身份）”**与**“代表哪个主体读写（用户/设备身份）”**：

1. **三路专属 UDS + `SO_PEERCRED` + 单公共写者锁（已落地 `ug-agent-sessiond`）：**
   - `ug-agent-sessiond` 按静态启动参数监听三类专属 Unix Domain Socket：
     - `/run/ugreen/session/ha.sock`（权限 `0660`，绑定 `caller_agent_id = "ha"`，支持 `--ha-peer-uid` 内核 `SO_PEERCRED` UID 白名单）；
     - `/run/ugreen/session/uclaw.sock`（权限 `0660`，绑定 `caller_agent_id = "uclaw"`，支持 `--uclaw-peer-uid`）；
     - `/run/ugreen/session/admin.sock`（权限 `0600`，仅挂载 `:purge` 管理擦除与探活路由，支持 `--admin-peer-uid`；普通 Agent Socket 访问 `/v1/admin/*` 一律返回 `403`）；
     - 支持 `--agent-socket <id>=<path>` 扩展未来第 N 个外部 Sub-Agent。
   - **单公共写者约束（`--public-writer`）：** A36/A37 设为 `--public-writer=ha`（AI NAS 设为 `uclaw`），服务端在非指定公共写者的 Socket 上直接拒绝一切 `session_public` 变更请求（`403`）；同时忽略请求载荷自报的 Agent 名称，将所有 `agent_private/*` 与 `memory/private/*` 访问强制锁定在监听 Socket 绑定的 `caller_agent_id` 名下。
   - **连接与请求体有界治理：** 请求体硬上限 `2 MiB`，采用有界 `JoinSet` 连接回收、Header 读超时与优雅停机（`GracefulShutdown`）。
2. **主体身份、核验等级与会话作用域硬隔离（`owner_id` + `security_tier`）：** 请求头必须同时携带 `x-subject-kind` 与 `x-speaker-verification`：
   - **已核验个人主体（`x-subject-kind: user` + `x-speaker-verification: verified`）：** 携带可信 `x-openid`，规范化为 `owner_id = "usr:{subject_id}"`、`security_tier = "verified"`；允许访问该用户名下 `'verified'` 会话、个人级 `shared_memories (scope_type='user')`、专属 `private_memories` 及家庭级 `shared_memories (scope_type='home')`。
   - **绑定账号但未核验说话人的语音（`x-subject-kind: user` + `x-speaker-verification: device_bound_unverified`）：** 规范化为 `owner_id = "usr:{subject_id}"`，但服务端强制锁定其会话访问级别为 `security_tier = "unverified_voice"`：**严禁读取或写入任何 `security_tier = 'verified'` 的线程消息（违规返回 `403`，防止未核验访客问“刚才说了什么”套取主人已核验查询过的私人文档摘要），同时严禁读取 `scope_type = 'user'` 的个人记忆或 `private_memories`**，仅可读 `scope_type = 'home'` 记忆与 `'unverified_voice'` 独立语音线程。
   - **受限家庭公共设备主体（`x-subject-kind: device_public` + `x-speaker-verification: public_unverified`）：** 携带网关签发的 `x-device-principal: dev:{home_id}:{device_sn}`（**严禁借用任何个人 `x-openid`**），规范化为 `owner_id = "dev:{home_id}:{device_sn}"`、`security_tier = "device_public"`；仅可读写该设备自身的 `'device_public'` 线程与 `scope_type = 'home'` 记忆，物理隔离一切 `usr:*` 数据。

---

## 2. 物理数据模型（四分区隔离表结构）

底层采用单个 SQLite WAL 数据库（`synchronous = NORMAL`, `foreign_keys = ON`, `busy_timeout = 1000ms`），完整覆盖 `ha_agent` `c302adc9` 基线 `ConversationRecordRepository` 的线程、分页、状态查询、偏好及**两阶段 CAS 重生成**合同：

### 2.1 公共会话层（`session_public`）

```sql
-- 1. 公共会话线程表（兼容 HA ha_threads 与 Uliya /threads 契约）
CREATE TABLE public_threads (
    thread_id               TEXT PRIMARY KEY,
    owner_id                TEXT NOT NULL,          -- 'usr:{subject}' 或 'dev:{home}:{sn}'，非空
    subject_kind            TEXT NOT NULL CHECK (subject_kind IN ('user', 'device_public')),
    security_tier           TEXT NOT NULL DEFAULT 'verified' CHECK (security_tier IN ('verified', 'unverified_voice', 'device_public')),
    home_id                 TEXT,
    thread_type             TEXT NOT NULL DEFAULT 'default', -- 兼容 'default' | 'voice' | 'agent' | 'audio'（'voice'/'audio' 语音线程受删除全量排除保护）
    title                   TEXT,
    pinned_expert_id        TEXT,
    preferences_json        TEXT NOT NULL DEFAULT '{}',
    content_revision        INTEGER NOT NULL DEFAULT 1, -- 覆盖新增、原位重生成更新、消息删除的单调递增版本号
    mutation_revision       INTEGER NOT NULL DEFAULT 0, -- 仅在原位重生成替换（UPDATE）或消息删除（DELETE）时递增，区分纯追加与历史改写
    last_run_id             TEXT,
    last_run_status         TEXT,                   -- 'running' | 'awaiting_input' | 'completed' | 'failed' | 'canceled'
    read_completed_run_id   TEXT,
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL,
    last_activated_at_ms    INTEGER NOT NULL
);
CREATE INDEX idx_public_threads_owner_active
    ON public_threads(owner_id, last_activated_at_ms DESC, thread_id DESC);

-- 2. 公共轮次与消息表（仅顶层入口 Agent 可写；完整保留 1130 逻辑时间与段内次序排序合同）
CREATE TABLE public_messages (
    message_seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id              TEXT NOT NULL UNIQUE,
    thread_id               TEXT NOT NULL REFERENCES public_threads(thread_id) ON DELETE CASCADE,
    owner_id                TEXT NOT NULL,
    turn_id                 TEXT NOT NULL,          -- 对应顶层 parent_turn_id / run_id
    role                    TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    ordinal                 INTEGER NOT NULL DEFAULT 0, -- 对齐 1130 ha_messages：user 为 0，同轮多段 assistant 依次递增
    source_user_message_id  TEXT,                   -- assistant 消息显式关联本轮 user message_id（对齐 1130 重生成定位合同）
    producer_agent_id       TEXT NOT NULL,          -- 顶层记账方（'ha' 或 AI NAS 下的 'uclaw'）
    executed_agents_json    TEXT NOT NULL DEFAULT '[]', -- 本轮实际参与执行的 Sub-Agent 列表，如 ["ha","uclaw"]
    content_text            TEXT NOT NULL,
    blocks_json             TEXT NOT NULL DEFAULT '[]',
    public_refs_json        TEXT NOT NULL DEFAULT '[]',
    input_snapshot_json     TEXT,                   -- user 消息可选保存当轮有界输入快照（paths/mentions/experts/skills/mode/think，<= 64KB），供无参 regenerateOf 还原
    idempotency_key         TEXT NOT NULL,          -- 唯一幂等键：'{turn_id}:{role}:{ordinal}'
    created_at_ms           INTEGER NOT NULL,       -- 逻辑轮次时间戳（assistant 沿用所属轮次逻辑时间，长短请求交错完成时不乱序）
    updated_at_ms           INTEGER NOT NULL,
    UNIQUE(thread_id, idempotency_key)
);
CREATE INDEX idx_public_messages_thread_order
    ON public_messages(thread_id, created_at_ms ASC, ordinal ASC, message_id ASC);
```

**`content_revision` 与 `mutation_revision` 强一致推进规则：** 凡是改变 `public_messages` 可见内容的任何事务——包括新增消息（`INSERT`）、重生成成功时的原位替换（`UPDATE`）或单条消息清理（`DELETE`）——**必须在同一 SQLite 写事务内执行 `content_revision = content_revision + 1`**；其中原位重生成替换（`UPDATE`）与消息删除（`DELETE`）**还必须同步执行 `mutation_revision = mutation_revision + 1`**。这使得内存缓存可凭 `content_revision` 精确失效，而 Phase 1 影子线程桥接可凭 `mutation_revision` 精准区分“纯追加增量”与“需轮换重建的历史改写”。

### 2.2 Agent 私有会话轨迹层（`agent_private/<agent_id>`，兼容无线程临时作用域）

为兼容客户端不传 `threadId` 的已认证即时请求（`x-ephemeral-session: true`），`thread_id` 设为可空外键：有公共线程时绑定 `thread_id` 享受 `ON DELETE CASCADE` 级联清理；无公共线程时 `thread_id = NULL`，按 `scope_key = 'ephemeral:{session_id}'` 隔离并强制附加有界 TTL（`expires_at_ms <= now + 30min`），既不触发外键错误，也不留下永久孤儿记录：

```sql
-- 3. Agent 私有轨迹与语义上下文表（服务端按 caller_agent_id 强制硬隔离）
CREATE TABLE agent_private_entries (
    entry_seq               INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id                TEXT NOT NULL,
    scope_key               TEXT NOT NULL,          -- 'thread:{thread_id}' 或 'ephemeral:{session_id}'
    thread_id               TEXT REFERENCES public_threads(thread_id) ON DELETE CASCADE,
    agent_id                TEXT NOT NULL,          -- 'ha' | 'uclaw' | 'agent_x'
    parent_turn_id          TEXT NOT NULL,          -- 关联生成该记录的 turn_id
    sub_task_id             TEXT,
    entry_kind              TEXT NOT NULL,          -- HA: 'semantic_context'; UClaw: 'tool_trajectory' | 'expert_state'
    payload_json            TEXT NOT NULL,          -- 各 Agent 内部自由演进 Schema，大小上限 <= 256KB
    superseded_by_turn_id   TEXT,                   -- 当关联的回复在重生成提交阶段被替换时，同事务标记新 turn_id 过滤旧轨迹
    expires_at_ms           INTEGER,                -- ephemeral 作用域强制非空（<= 30 分钟）
    idempotency_key         TEXT NOT NULL,
    created_at_ms           INTEGER NOT NULL,
    CHECK (
        (thread_id IS NOT NULL AND scope_key = 'thread:' || thread_id)
        OR (thread_id IS NULL AND scope_key LIKE 'ephemeral:%' AND expires_at_ms IS NOT NULL)
    ),
    UNIQUE(agent_id, scope_key, idempotency_key)
);
CREATE INDEX idx_agent_private_active_lookup
    ON agent_private_entries(agent_id, owner_id, scope_key, superseded_by_turn_id, entry_seq DESC);
```

### 2.3 双层长期记忆表（`memory/shared` 与 `memory/private/<agent_id>`）

```sql
-- 4. 跨 Agent 受控公共记忆表（带 CAS revision 与墓碑软删除）
CREATE TABLE shared_memories (
    memory_id               TEXT PRIMARY KEY,
    scope_type              TEXT NOT NULL CHECK (scope_type IN ('user', 'home')),
    scope_id                TEXT NOT NULL,          -- 'user' 时为 usr:{subject}；'home' 时为 home_id
    category                TEXT NOT NULL,
    memory_key              TEXT NOT NULL,
    value_json              TEXT NOT NULL,
    revision                INTEGER NOT NULL DEFAULT 1,
    source_agent_id         TEXT NOT NULL,
    source_turn_id          TEXT,
    deleted_at_ms           INTEGER,                -- 非 NULL 表示墓碑删除，保留 7 天供增量失效同步后物理清除
    updated_at_ms           INTEGER NOT NULL,
    UNIQUE(scope_type, scope_id, category, memory_key)
);
CREATE INDEX idx_shared_memories_scope_updated
    ON shared_memories(scope_type, scope_id, updated_at_ms DESC);

-- 5. Agent 专属私有记忆表（按 caller_agent_id 硬隔离，仅允许 subject_kind='user' 写入个人偏好）
CREATE TABLE private_memories (
    agent_id                TEXT NOT NULL,
    owner_id                TEXT NOT NULL,
    namespace               TEXT NOT NULL DEFAULT 'default',
    memory_key              TEXT NOT NULL,
    value_json              TEXT NOT NULL,
    revision                INTEGER NOT NULL DEFAULT 1,
    updated_at_ms           INTEGER NOT NULL,
    PRIMARY KEY (agent_id, owner_id, namespace, memory_key)
);
```

### 2.4 `memory/shared` 首发受控白名单 Schema

只有命中以下白名单类别的结构化条目允许写入 `shared_memories`；其余自由经验一律写入调用方自己的 `private_memories`：

| `category` | 允许 `scope_type` | 结构示例 | 权限约束 |
| --- | --- | --- | --- |
| `profile.address_term` | `user` | `{ "preferredTitle": "栋哥", "locale": "zh-Hans" }` | 仅影响回复称谓与语种偏好。 |
| `home.space_alias` | `home` | `{ "alias": "孩子房", "canonicalRoom": "次卧" }` | 辅助指代理解，执行前仍走 HA 设备目录 grounding。 |
| `media.preference` | `user` | `{ "favoriteGenres": ["jazz"], "defaultVolumeCap": 40 }` | 辅助音乐/影视推荐，不覆盖当次显式指令。 |
| `archive.explicit_rule` | `user` | `{ "domain": "invoice", "groupBy": "invoice_month" }` | 仅由用户显式表达“以后都按……”时写入；高风险删除操作永远不允许通过记忆免确认。 |

---

## 3. UDS HTTP/JSON 核心接口规范

### 3.1 单次往返融合视角读取（基于 `contentRevision` 校验）

`POST /v1/views/turn-context` —— 一次 UDS 调用（`< 2ms`）取出调用方视角下的有效上下文（自动排除 `superseded_by_turn_id IS NOT NULL` 的已替换旧私有轨迹）：

- **请求体：**
  ```json
  {
    "threadId": "thr_019a8c80",
    "homeId": "home_default",
    "publicMessageLimit": 12,
    "privateEntryLimit": 10,
    "privateEntryKinds": ["tool_trajectory", "expert_state"],
    "includeSharedMemory": true,
    "includePrivateMemoryNamespaces": ["default", "file-organizer"],
    "knownThreadContentRevision": 18,
    "knownSharedMemoryUpdatedAtMs": 1794790000000
  }
  ```
- **响应体：**
  ```json
  {
    "threadExists": true,
    "threadMeta": {
      "threadId": "thr_019a8c80",
      "threadType": "default",
      "contentRevision": 19,
      "mutationRevision": 0,
      "maxMessageSeq": 42
    },
    "publicMessagesUpToDate": false,
    "publicMessages": [ ... ],
    "privateEntries": [ ... ],
    "sharedMemories": [ ... ],
    "sharedMemoryTombstones": [ ... ],
    "privateMemories": [ ... ]
  }
  ```
  - 当请求传入 `ephemeralSessionId`（无 `threadId` 的即时请求）时，服务端不查 `public_threads`，固定返回 `"threadExists": false, "threadMeta": null, "publicMessages": []`，并按 `scope_key = 'ephemeral:{ephemeralSessionId}'` 返回未过期的 `privateEntries` 及当前核验等级允许的记忆视图。
  - 当传入 `threadId` 而线程已被删除时，返回 `"threadExists": false, "threadMeta": null`，调用方立即清除该线程的本地内存缓存。
  - 仅当 `threadExists == true` 且客户端传入的 `knownThreadContentRevision == threadMeta.contentRevision` 时，服务端返回 `"publicMessagesUpToDate": true` 并省略 `publicMessages` 载荷（非省略时按 `created_at_ms DESC, ordinal DESC, message_id DESC` 取最近 N 条再反转为正序上下文）。

### 3.2 会话与记忆写入及两阶段重生成合同（对齐 1130 基线）

| 分类 | 方法与路径 | 行为与事务合同 |
| --- | --- | --- |
| 线程管理 | `POST /v1/threads`<br>`GET /v1/threads`<br>`PATCH /v1/threads/{thread_id}`<br>`POST /v1/threads/{thread_id}:delete`<br>`POST /v1/threads/{thread_id}:read`<br>`POST /v1/threads:status` | 线程创建（绑定 `security_tier`）、按当前核验等级过滤的游标分页、重命名/偏好保存、级联删除（`ON DELETE CASCADE` 同步清除公共消息与所有 Agent 私有轨迹）、已读更新。 |
| **公共消息分页查询（严格保持 `1130` 排序合同）** | `GET /v1/threads/{thread_id}/messages` | **逐项对齐 `c302adc9` `SqliteConversationRecordRepository::list_messages`：** 校验 `owner_id` 一致且调用方核验等级满足线程 `security_tier`（否则 `403`）；支持 `limit`（`1..=MAX_CONVERSATION_MESSAGE_LIMIT`）、`offset`（`>= 0`）、`order`（`asc \| desc`）；**严格按 `(created_at_ms ASC/DESC, ordinal ASC/DESC, message_id ASC/DESC)` 排序**（而非物理插入序号 `message_seq`），确保长短请求交错完成或重生成原位更新后，前端分页与 `agent-gateway` 语音结束通知读取的顺序与既有基线完全一致；返回 `{ threadId, messages, total, limit, offset }`。 |
| **重生成准备（阶段 1：纯只读校验）** | `POST /v1/threads/{thread_id}:prepare-regenerate` | **严格对齐 HA `c302adc9` `prepare_message_regenerate`：纯只读查询，零归档、零修改。** 校验 `owner_id` 与 `security_tier`、目标消息 `role == 'assistant'`，优先按 `source_user_message_id`（为空时回退查找同 `turn_id` 且 `(created_at_ms, ordinal, message_id)` 位于目标之前的最近一条 `user` 消息）定位原用户消息，返回 `{ userMessage (含 inputSnapshotJson), assistantMessage }` 快照。生成中途失败时原回复与上下文完好无损。 |
| **轮次落库、后台纯助手通知与重生成提交（阶段 2：CAS 写入）** | `POST /v1/threads/{thread_id}/user-messages`<br>`POST /v1/threads/{thread_id}/notices`<br>`POST /v1/threads/{thread_id}/turns:record` | • 普通轮次：幂等写入 `user` 原话（`ordinal = 0`，持久化有界 `input_snapshot_json` 含 `paths / mentions / experts / skills / mode / think`）与最终 `assistant` 回复（`ordinal = 1..k`，沿用所属轮次逻辑 `created_at_ms`，强制写入 `source_user_message_id = user_message.message_id`），递增 `content_revision`。<br>• **后台异步纯助手通知（`POST /v1/threads/{thread_id}/notices`）：** 专供 Master `master_outbox_notices` 投递后台确认卡（`custom` 块 `ugreen.subagent.interrupt`）与后台终态摘要；仅写入 `role = 'assistant'` 消息，**绝不伪造 `user` 消息**，按 `notice_id` 幂等去重并递增 `content_revision`。<br>• **带 `regeneration` 期望快照的轮次提交：** 单写事务内 CAS 核对库中目标 `assistant` 消息（同 `thread_id`）与配对 `user` 消息未变更且新 `blocks` 非空（否则 `409 / 400`）；原位 `UPDATE` 目标 `assistant` 消息行，更新 `turn_id = new_turn_id`、**`source_user_message_id = expected.user_message.message_id`**、`content_text`、`blocks_json`、`public_refs_json`、`updated_at_ms`，**保留原 `message_id`、`ordinal`、`created_at_ms` 及原 `user` 消息（含 `input_snapshot_json`）不变**；同事务将原 `old_turn_id` 的 `agent_private_entries` 标记 `superseded_by_turn_id = new_turn_id`，并同时递增 `public_threads.content_revision` 与 `mutation_revision`。 |
| **Agent 私有轨迹写入与清理（支持有线程与无线程）** | `POST /v1/private-entries`<br>`POST /v1/private-entries:clear` | 写入或清理调用方自身的 `SemanticContext` 或工具轨迹，服务端强制填入 `agent_id = caller_agent_id`。载荷二选一传入 `threadId`（校验线程归属与 `security_tier`，置 `scope_key = 'thread:{id}'`，单线程上限 256 条淘汰最旧项）或 `ephemeralSessionId`（置 `thread_id = NULL`、`scope_key = 'ephemeral:{id}'`，强制 `expires_at_ms <= now + 1800000` 且单作用域上限 32 条，超限淘汰最旧项）。 |
| 公共记忆 CAS 读写与删除 | `GET /v1/memories/shared`<br>`PUT /v1/memories/shared`<br>`DELETE /v1/memories/shared/{memory_id}` | `PUT` 携带 `expectedRevision`（新建传 `0`），冲突返回 `409`；`DELETE` 写入 `deleted_at_ms` 墓碑（幂等）。 |
| Agent 私有记忆读写 | `GET /v1/memories/private`<br>`PUT /v1/memories/private`<br>`DELETE /v1/memories/private/{namespace}/{key}` | 仅读写 `caller_agent_id` 专属记忆空间。 |
| 主体合规擦除（**仅限 `admin.sock`**） | `POST /v1/admin/subjects/{owner_id}:purge`<br>（兼容 `/v1/admin/subjects/{owner_id}/purge`） | **仅挂载于 `admin.sock`（`0600` + `--admin-peer-uid`）**；普通 Agent Socket 调用一律 `403`。单事务物理清除 `ug-agent-sessiond` 内该主体的全部公共会话、已接入 Agent 私有轨迹与个人记忆；Phase 1 下与 UClaw 本地数据目录的协同清理边界见 §4.1 第 3 条。 |

---

## 4. 分阶段接入路线与两端 Provider 适配设计

实机核查确认：`uclaw v1.0.0` 当前在内部使用 `bun:sqlite`（`${storage_path}/@uclaw/data/app.sqlite`）维护 `threads / runs / run_events / thread_message_projections`（带复合外键约束），并在 `kruntime` 虚拟磁盘工作区（`.users/<user>/`）以 Markdown 文件（`MEMORY.md`、`USER.md`、`AGENTS.md`）形式供内置 Agent 读写记忆。

为避免将 UClaw 存储内部重构与 A36/A37 首期业务打通强耦合，采用 **“统一服务先行交付、Phase 1 率先支撑 HA、Phase 2 UClaw 适配并轨”** 的实施路径：

### 4.1 Phase 1：HA 率先接入，承载全机单一权威公共历史

1. **客户端与 HA 100% 切换至 `ug-agent-sessiond`：**
   - `HA Master` 通过 `adapter-store-session` 连接 `/run/ugreen/session/ha.sock`，统一承担全机所有对话轮次（纯 HA、纯 UClaw、跨 Agent 复合及两阶段重生成）的 `public_threads` 与 `public_messages` 读写；
   - `HaDomainSubAgent` 通过 `SessionServiceDomainContextRepository` 将设备 `semantic_context` 写入 `agent_private/ha`，并读取 `shared_memories` 中的房间别名与称谓偏好；
   - 北向 Uliya 与 `agent-gateway` 语音结束通知全部通过 HA Master 查询 `ug-agent-sessiond`，**用户在 Phase 1 即拥有单一、连续、无重复记账的完整会话时间线**。
2. **UClaw 暂保内部存储，由 Master 做轻量边界同步：**
   - `uclaw v1.0.0` 在 Phase 1 保留本地 `app.sqlite` 与 `MEMORY.md` 零代码大改；
   - 跨 Agent 对话上下文衔接由 HA `adapter-subagent-agui` 基于 `public_threads.content_revision` 差量对比，将中间发生的同 `security_tier` HA 公开轮次摘要前置注入；
   - 用户在北向删除单个线程时，HA Master 在清理 `ug-agent-sessiond` 后将对应 `remote_thread_id` 写入本地持久待清理队列重试调用 `POST /threads/{remote_thread_id}/delete` 直至 `200` 或 `404001`。
3. **Phase 1 账号注销 / AI 数据重置的跨组件清理边界：**
   - 由于 `uclaw v1.0.0` 尚未将 `app.sqlite` 与 `${storage_path}/@uclaw/.users/<openid>/`（及虚拟盘中的 `MEMORY.md` / `USER.md`）迁入 `ug-agent-sessiond`，且其 HTTP 接口暂无主体级 `:purge` 端点，**Phase 1 的主体级数据擦除由固件 / AIConsole 账号生命周期清理脚本统一编排**：在调用 `ug-agent-sessiond` `POST /v1/admin/subjects/{owner_id}:purge` 的同时，在受管停止窗口或清理钩子中按 `owner_openid` 清理 UClaw `app.sqlite` 关联行与 `${storage_path}/@uclaw/.users/<openid>/` 用户工作区目录（两者均确认完成后才返回重置成功）；Phase 2 UClaw 迁入 `SessionMemoryProvider` 后收敛为 `ug-agent-sessiond` 单点擦除。

### 4.2 Phase 2：UClaw 适配 `SessionMemoryProvider` 改造指引

进入 Phase 2 后，UClaw 连接 `/run/ugreen/session/uclaw.sock`（固定绑定 `caller_agent_id = "uclaw"`），按以下两个接缝完成内部适配并退役影子线程：

1. **Drizzle 会话投影层解耦：** 将直接写 `thread_message_projections` 的逻辑收敛到 `SessionMemoryProvider`，根据请求头是否携带 `x-parent-turn-id` 自动切换独立模式与子任务模式（核心业务与内置 7 个子 Agent 零分支）：

| 业务动作 | AI NAS 独立模式 (`parentTurnId == null`) | A36/A37 子任务模式 (`parentTurnId != null`) |
| --- | --- | --- |
| 读取会话上下文 | 调 `/v1/views/turn-context`（读 `session_public` + `agent_private/uclaw`） | **有线程与无线程自适应**：若 `x-ephemeral-session != true` 按 `threadId` 读取完整公共对话与私有轨迹；若 `x-ephemeral-session == true` 按 `ephemeralSessionId` 读取 30 分钟有界私有上下文与记忆，不访问 `public_threads`。 |
| 记录本轮用户消息 | 调 `/user-messages` 写入 `session_public` | **No-op（跳过）**：顶层记账由 HA Master 唯一负责。 |
| 记录内部工具调用 / 子 Agent 轨迹 | 调 `POST /v1/private-entries`（传 `threadId`）写入 `agent_private/uclaw` | **完全一致**：调 `POST /v1/private-entries`（有线程传 `threadId`，无线程传 `ephemeralSessionId` 并附 30 分钟 TTL，不触发外键冲突）。 |
| 记录最终对外回复 | 调 `/turns:record` 写入 `session_public` | **仅随 `A2A-Lite` 终态返回给 Master**，Provider 不写 `session_public`；由 Master 汇总后统一调用 `/turns:record`（含重生成 CAS 替换）。 |

2. **`kruntime` 虚拟磁盘记忆桥接（无需重写内置 Agent Prompt）：**
   - UClaw 内置 `kruntime` 已具备 `model.before` 与 `model.after` 生命周期钩子；
   - 在 `model.before` 阶段，从 `/v1/views/turn-context` 返回的 `sharedMemories` 与 `privateMemories` 渲染生成当前用户工作区的只读/受控虚拟 `USER.md` 与 `MEMORY.md` 视图；
   - 在记忆工具更新 `MEMORY.md` / `USER.md` 时，拦截虚拟文件写操作并同步调用 `PUT /v1/memories/private`（命中第 2.4 节受控显式规则时经 CAS 写入 `PUT /v1/memories/shared`），实现文件式记忆体验与结构化多 Agent 底座的无感对齐。

### 4.3 HA 存储端口与本地运行状态职责矩阵

| HA Runtime Port / 表 | 持有层级 | A35 装配实现 | A36/A37 装配实现（Phase 1 即到位） | 说明 |
| --- | --- | --- | --- | --- |
| `TurnAdmissionRepository` + `MasterTurnPlanRepository` | **`MasterOrchestrator` 顶层** | `SqliteStore`（本地库） | `SqliteStore`（HA 本地库） | **覆盖全部纯 HA、纯 UClaw 与复合请求**：在记账和路由前执行 `turn_id + request_digest` 冲突检测与回执重放，并冻结不可变的任务分配。 |
| `ConversationRecordRepository` | **`MasterOrchestrator` 顶层** | `SqliteConversationRecordRepository` | `SessionServiceConversationRepository` | 对接 `/v1/threads*`、`/user-messages`、`/turns:record`，统一承担公共会话与两阶段重生成记账。 |
| `SharedMemoryRepository`（新增） | `MasterOrchestrator` & `HaDomainSubAgent` | `NoopSharedMemoryRepository` | `SessionServiceMemoryRepository` | 读取家庭空间别名、称谓与媒体偏好。 |
| `DomainContextRepository` | `HaDomainSubAgent` 子层 | `SqliteStore::context` | `SessionServiceDomainContextRepository` | 对接 `/private-entries`（`entry_kind = "semantic_context"`），写入 `agent_private/ha`。 |
| `PendingInteractionRepository` / `ExecutionJournal` | `HaDomainSubAgent` 子层 | `SqliteStore`（本地库） | `SqliteStore`（HA 本地库） | HA 内部设备待确认快照与底层原始 CLI 执行日志，自管不外泄。 |
| `AgUiRunRepository` / `master_subagent_threads` | `MasterOrchestrator` / Adapter | `SqliteStore`（本地库） | `SqliteStore`（HA 本地库） | 北向顶层 `run_id` 的 SSE 事件缓冲（含 `security_tier` 门禁）及 Phase 1 影子线程映射表。 |

---

## 5. 故障隔离与容量治理

1. **禁止双写分叉：** A36/A37 配置为 `session_service` 模式时，若 `ug-agent-sessiond` UDS 不可达或超时（单次调用硬超时 `300ms`），写接口直接返回 `PersistenceUnavailable` 错误，**严禁静默切回 HA 本地 SQLite 写入另一份平行会话历史**。
2. **有界存储、旧库自动迁移与后台清理：**
   - HTTP 请求体硬上限 `2 MiB`；单条 `public_messages.blocks_json` 与 `agent_private_entries.payload_json` 硬上限 `256 KB`；单线程 `agent_private_entries` 上限 `256` 条，单 `ephemeral` 作用域上限 `32` 条；
   - `SessionStore::open` 启动时自动检测旧版 `agent_private_entries` 约束并执行幂等表结构迁移，保证存量测试/升级设备零损坏；
   - `ug-agent-sessiond` 每小时清理已过期的 `agent_private_entries`（`expires_at_ms < now` 或已被重生成替换且超过保留窗口）及超过 7 天的 `shared_memories` 墓碑记录。
   - **当前仓内结构（`agent-session-service`）：** Workspace 包含 `crates/session-service-contract`、`crates/session-service-store` 与 `crates/ug-agent-sessiond` 三个 Crate，已完成全量单元与 UDS 集成测试验证；下一阶段由基础服务/固件线补齐交叉编译、UPK 打包与 `ug_agent_session_serv.service` 编排。

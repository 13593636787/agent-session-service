# Agent Session Service API 接口文档

本文档面向接入 `agent-session-service` 的全部调用方（**Uliya App（经由 `master-agent` 透传）**、**`master-agent`**、**`ha_agent`**、**`uclaw`** 及 **运维/账号治理端**），完整说明所有 HTTP over UDS 接口的职责边界、调用方分工、鉴权与安全分级规范、统一接口总表、逐接口请求/响应示例、核心召回接入指南以及典型业务调用时序。

---

## 目录

1. [接入基础、调用方分工与鉴权规范](#1-接入基础调用方分工与鉴权规范)
   - [1.1 调用方职责与接口使用分工（速查）](#11-调用方职责与接口使用分工速查)
   - [1.2 传输协议、Socket 绑定与 CLI 启动覆盖](#12-传输协议socket-绑定与-cli-启动覆盖)
   - [1.3 三档主体安全分级与必传请求头](#13-三档主体安全分级与必传请求头)
   - [1.4 通用协议约定（JSON 风格、分档限流与错误码）](#14-通用协议约定json-风格分档限流与错误码)
   - [1.5 多语言支持与 `lang` 参数统一解析规范](#15-多语言支持与-lang-参数统一解析规范)
2. [API 接口总表](#2-api-接口总表)
3. [逐接口详细说明](#3-逐接口详细说明)
   - [3.1 健康检查与就绪探针（1 个）](#31-健康检查与就绪探针1-个)
   - [3.2 公共会话线程与消息读写接口（4 个，服务 Uliya App 与各 Agent）](#32-公共会话线程与消息读写接口4-个服务-uliya-app-与各-agent)
   - [3.3 对话消息写入与 Agent 私有轨迹接口（3 个，各业务 Agent 直接调用）](#33-对话消息写入与-agent-私有轨迹接口3-个各业务-agent-直接调用)
   - [3.4 上下文召回接口（3 个，各业务 Agent 直接调用）](#34-上下文召回接口3-个各业务-agent-直接调用)
   - [3.5 长期记忆召回与统一双表读写接口（8 个，各业务 Agent 与设置页协同）](#35-长期记忆召回与统一双表读写接口8-个各业务-agent-与设置页协同)
   - [3.6 一体化低延迟融合视图召回接口（1 个，各业务 Agent 直接调用）](#36-一体化低延迟融合视图召回接口1-个各业务-agent-直接调用)
   - [3.7 管理员合规擦除接口（1 个，Admin Socket 专用）](#37-管理员合规擦除接口1-个admin-socket-专用)
4. [核心召回接口专项使用指南](#4-核心召回接口专项使用指南)
   - [4.1 公共记忆召回：6 类认知记忆结构与客户端接入指南](#41-公共记忆召回6-类认知记忆结构与客户端接入指南)
   - [4.2 公共上下文召回：4 KB 滚动摘要 + 最近对话轮次](#42-公共上下文召回4-kb-滚动摘要--最近对话轮次)
   - [4.3 私有记忆召回：超时控制与降级方案](#43-私有记忆召回超时控制与降级方案)
   - [4.4 私有上下文召回：超时/轮次/字节控制与降级方案](#44-私有上下文召回超时轮次字节控制与降级方案)
5. [典型业务链路与标准调用时序指南](#5-典型业务链路与标准调用时序指南)
   - [5.1 场景 A：Uliya App 基础会话读写与设置页记忆管理](#51-场景-auliya-app-基础会话读写与设置页记忆管理)
   - [5.2 场景 B：多 Agent 协同对话与认知记忆维护链路](#52-场景-b多-agent-协同对话与认知记忆维护链路)
   - [5.3 场景 C：UClaw 虚拟 `.md` 磁盘桥接、纯存储模式与统一双表读写](#53-场景-cuclaw-虚拟-md-磁盘桥接纯存储模式与统一双表读写)
   - [5.4 客户端接入最佳实践 Checklist](#54-客户端接入最佳实践-checklist)

---

## 1. 接入基础、调用方分工与鉴权规范

### 1.1 调用方职责与接口使用分工（速查）

`agent-session-service` 聚焦**上下文对话与长期记忆管理**核心职责，全部暴露接口收敛为 **21 个正交 HTTP over UDS 接口**（不直接对公网或移动端暴露端口；含 1 个无模型高并发四源融合视图召回接口 `POST /v1/recall/fused`）。不同调用方按职责分工接入不同接口：

| 调用方角色 | 接入方式 / Socket | 核心职责 | 应该调用的接口 |
| :--- | :--- | :--- | :--- |
| **Uliya App**<br>（移动端 / 桌面端 UI） | 不直连 UDS；由 **`master-agent`** 鉴权后通过 `master.sock` 代理转发 | 会话列表分页、创建/编辑/删除单个会话、拉取消息历史、发收消息、设置页管理 6 类公共记忆 | • 线程读写：`GET /v1/threads`、`PUT /v1/threads`、`DELETE /v1/threads/{thread_id}`、`GET /v1/threads/{thread_id}/messages`<br>• 对话收发：`POST /v1/messages`（经 `master-agent` 落库并自动同步至公共线程表）<br>• 设置页公共记忆管理：`GET /v1/memory/public`、`PUT /v1/memory/public`、`DELETE /v1/memory/public` |
| **`master-agent`**<br>（总控编排 Agent，唯一 `public_writer = true`） | 直连 `master.sock` | ① 承接 Uliya App 的会话线程读写、公开对话落盘与可配置滚动摘要（受 `[maintenance].summary_enabled` / `summary_max_bytes` 控制）；<br>② 唯一负责显式 `PUT/DELETE /v1/memory/public` 公共记忆维护；`POST /v1/messages` 自动提取与全 Agent 统一走「公共优先 → 私有回退」并独立维护自身私有记忆与 `autoDream`；<br>③ 拆分子任务编排给 `ha_agent` / `uclaw` 并按回复偏好汇总答复 | • 线程与公开对话：`GET/PUT /v1/threads`、`DELETE /v1/threads/{thread_id}`、`GET /v1/threads/{thread_id}/messages`、`POST /v1/messages`（`manage_memory` 默认 `true`，支持三档安全分级；`verified` 走公共优先 → 私有回退）<br>• 上下文与公共记忆读取：`POST /v1/context/public`、`POST /v1/memory/public/recall`（全三档只读）、`GET /v1/memory/public`<br>• 自身私有轨迹与私有记忆：`GET/POST /v1/private-entries`、`GET/PUT/DELETE /v1/memory/private`、`POST /v1/memory/private/recall`（含 `autoDream`）<br>• 公共记忆显式增删改：`GET/PUT/DELETE /v1/memory/public`（严格限定 6 类执行偏好，唯一写者；`?all=true` 清空并推进屏障） |
| **`ha_agent`**<br>（智能家居控制 Agent，`public_writer = false`） | 直连 `ha_agent.sock` | ① 只读消费 6 类家庭/用户公共记忆完成设备 Grounding 与安全护栏（非 `verified` 档位亦可只读家庭级 `device_aliases`/`clarification_defaults`）；<br>② `POST /v1/messages`（`verified` + `manage_memory: true`）自动走「公共优先 → 私有回退」维护公共或自身私有记忆与 `autoDream`，并支持显式私有记忆增删改与快捷语音临时轨迹 | • Grounding 召回：`POST /v1/memory/public/recall`（全三档毫秒级家居控制记忆）、`GET /v1/memory/public`（只读）<br>• 私有对话与上下文检索：`POST /v1/messages`（可选 `manage_memory`；`verified` 统一公共优先 → 私有回退）、`POST /v1/context/public`、`POST /v1/context/private/recent`、`POST /v1/context/private/search`<br>• 统一私有记忆读写与召回：`POST /v1/memory/private/recall`、`GET/PUT/DELETE /v1/memory/private`（纯文本存储，与自动提取记忆一视同仁）<br>• 自由轨迹 / 30 分钟免线程语音上下文：`GET /v1/private-entries`（查询）、`POST /v1/private-entries`（写入或 `clear: true` 清理） |
| **`uclaw`**<br>（综合任务 / 工具执行 Agent，`public_writer = false`） | 直连 `uclaw.sock` | ① 只读消费公开上下文与 6 类公共记忆；<br>② `POST /v1/messages`（`verified` + `manage_memory: true`）自动走「公共优先 → 私有回退」维护公共或自身私有记忆与 `autoDream`，支持纯文本显式归档规则与 `kruntime` `MEMORY.md` 虚拟磁盘桥接；<br>③ 按需选择托管记忆（`manage_memory: true`）或仅存对话自管记忆（`manage_memory: false`） | • 上下文与记忆检索：`POST /v1/context/public`、`GET /v1/threads/{thread_id}/messages`、`POST /v1/memory/public/recall`、`POST /v1/memory/private/recall`、`POST /v1/context/private/search`、`POST /v1/context/private/recent`<br>• 私有对话与轨迹读写：`POST /v1/messages`（默认 `manage_memory: true` 触发公共优先 → 私有回退提取与 `autoDream`；传 `manage_memory: false` 仅做对话存储与检索）、`GET/POST /v1/private-entries`（查询、写入或 `clear: true` 清理）<br>• 显式归档规则与 `MEMORY.md` 虚拟磁盘桥接：`GET/PUT/DELETE /v1/memory/private`（纯文本写入统一 `private_memories` 表，自动参与 `recall`、`extract_private` 与 `autoDream`） |
| **运维 / 账号治理端**<br>（Admin 进程） | 直连 `admin.sock`（`admin = true`） | 服务存活/就绪巡检、用户账号注销 / 设备解绑后的全库物理合规擦除 | • 探针：`GET /healthz`（存活）、`GET /healthz?ready=true`（就绪，含 SQLite + 模型 UDS）<br>• 合规擦除：`POST /v1/admin/subjects/{owner_id}:purge`（支持跨全家庭或指定家庭，覆盖用户与设备主体） |

> **一句话选型建议**：
> - **Uliya App 列表/翻页/新建/编辑/删会话** → 走 4 个精简线程接口（`GET/PUT /v1/threads`、`DELETE /v1/threads/{thread_id}`、`GET /v1/threads/{thread_id}/messages`）+ `POST /v1/messages`（经由 `master-agent` 透传）。
> - **Agent 每轮开工前取上下文与记忆** → 若追求毫秒级低延迟（`< 5ms`，零大模型调用）一次拉齐最近对话、6 类公共记忆、私有记忆与历史私有上下文，直接调用一体化融合视图 **`POST /v1/recall/fused`**；若需要 LLM 深度语义核验与第二层零词面关联，则并行调用 `POST /v1/context/public`、`POST /v1/memory/public/recall`、`POST /v1/memory/private/recall` 与 `POST /v1/context/private/search`（自由轨迹走 `GET /v1/private-entries`）。
> - **Agent 沉淀对话 vs 沉淀自由结构草稿** → 常规对话轮次走 `POST /v1/messages`（`manage_memory` 默认 `true` 自动触发记忆与摘要维护，传 `false` 仅存储对话）；不需要语义提取的中间规划/工具草稿/30 分钟免线程语音上下文走 `GET/POST /v1/private-entries`。
> - **统一双表长期记忆与全 Agent 级联维护** → 底层仅维护 **公共记忆 `shared_memories`**（`GET/PUT/DELETE /v1/memory/public` + `POST /v1/memory/public/recall`，严格 6 类，显式写删仅限 `master-agent`，而 `POST /v1/messages` 对全部 `verified` Agent 统一按「公共优先 → 私有回退」自动维护）和 **私有记忆 `private_memories`**（`GET/PUT/DELETE /v1/memory/private` + `POST /v1/memory/private/recall`，纯文本，各 Agent 含 `master-agent` 独享读写与 `autoDream`）两张表。无论是自动提取还是各 Agent 显式写入（含 UClaw 显式纯文本归档规则与 `MEMORY.md` 虚拟磁盘桥接），均存于 `private_memories` 并同等参与 `recall`、`extract_private` 与 `autoDream`。

---

### 1.2 传输协议、Socket 绑定与 CLI 启动覆盖

服务仅通过 **Unix Domain Socket (UDS)** 提供 HTTP/1.1 JSON API，每个 Agent 绑定独立的 Socket 文件，并通过 Linux `SO_PEERCRED` 校验调用方进程 UID：

| 角色 / Agent ID | 默认 Socket 路径（见 `service.example.toml`） | `public_writer` | 权限边界说明 |
| :--- | :--- | :---: | :--- |
| `master-agent` | `/run/agent-session/master.sock` | `true` | 唯一公共会话线程、滚动摘要与显式 `PUT/DELETE /v1/memory/public` 写者（含代理 Uliya App）；同时与全 Agent 统一走「公共优先 → 私有回退」并维护自身私有记忆与 `autoDream` |
| `ha_agent` | `/run/agent-session/ha_agent.sock` | `false` | 读写自身私有对话/轨迹/统一私有记忆（含显式 CRUD），`POST /v1/messages` 统一走「公共优先 → 私有回退」自动提取；对公共线程、公共上下文与显式公共记忆接口只读 |
| `uclaw` | `/run/agent-session/uclaw.sock` | `false` | 读写自身私有对话/轨迹/统一私有记忆（含显式归档规则与 `MEMORY.md` 虚拟磁盘桥接），`POST /v1/messages` 统一走「公共优先 → 私有回退」自动提取；对公共线程、公共上下文与显式公共记忆接口只读 |
| `admin`（可选） | 配置文件中 `admin = true` 的 Socket | `false` | 仅暴露 `/healthz` 与 `/v1/admin/subjects/{owner_id}:purge` 运维擦除接口；普通 Agent Socket 访问 `/v1/admin/*` 统一返回 `403 forbidden` |

> **身份强绑定约束**：`agent_id` 由连接的 UDS Socket 强绑定。请求体或查询参数中的 `agent_id` / `agentId` 可省略；若传入，必须与当前 Socket 绑定的 `agent_id` 完全一致，否则返回 `403 forbidden`（已废弃旧标识 `"master_agent"`，请统一使用 `"master-agent"`）。

**进程启动与 CLI 覆盖参数**：
`ug-agent-sessiond --config <toml>` 向下兼容原配置文件启动，同时支持以下可选覆盖参数（全部覆写完成后统一执行 `Config::validate()`，遇到未定义参数直接拒绝启动）：
- `--console-config <path>`：安全校验（防符号链接与 TOCTOU）并读取 `console_config.json` 中的 `storage_path`，自动展开配置中的 `${storage_path}` 或落盘至 `${storage_path}/agent-session/session.sqlite`；
- `--db-path <path>`：覆盖 SQLite 数据库路径；
- `--public-writer <agent_id>`：覆盖唯一 `public_writer` 标识；
- `--agent-socket <agent_id>=<path>`：覆盖指定 Agent 的监听 UDS 路径（可重复传入）；
- `--ha-peer-uid <uid>` / `--uclaw-peer-uid <uid>` / `--admin-peer-uid <uid>`：覆盖对应 Socket 的 `SO_PEERCRED` 允许 UID。

---

### 1.3 三档主体安全分级与必传请求头

除 `/healthz`（含 `?ready=true`）与 `admin.sock` 上的 `/v1/admin/subjects/{owner_id}:purge` 外，所有业务接口均须在 HTTP Header 中携带主体鉴权信息。系统按 `(x-subject-kind, x-speaker-verification)` 严格划分 **3 档安全分级（`security_tier`）**，各档位之间线程与数据物理隔离：

| 安全档位 (`security_tier`) | `x-subject-kind` | `x-speaker-verification` | 身份头要求 | 允许访问的数据与接口边界 |
| :--- | :--- | :--- | :--- | :--- |
| **`verified`**<br>（已认证个人用户） | `user` | `verified` | 必传 `x-openid` + `x-home-id`；**严禁**携带 `x-device-principal` | **全功能访问**：本用户 `verified` 线程、`home` + `user` 6 类公共记忆、自身私有轨迹、自身统一私有记忆（自动提取与显式 CRUD/虚拟 `.md`）及全部认知维护接口 |
| **`unverified_voice`**<br>（绑定设备但未过声纹） | `user` | `device_bound_unverified` | 必传 `x-openid` + `x-home-id`；**严禁**携带 `x-device-principal` | **受限访问**：仅允许访问本用户 `unverified_voice` 线程、本档位私有轨迹，以及 `GET /v1/memory/public` 与 `POST /v1/memory/public/recall` 中的 `home` 作用域公共记忆（只读，仅 `device_aliases`/`clarification_defaults`，4 类个人项置空、`media_matched: false`）；禁止读写个人 `user` 记忆、私有记忆及全部其余认知接口；访问 `verified` 线程返回 `403` |
| **`device_public`**<br>（无用户态公共设备） | `device_public` | `public_unverified` | 必传 `x-device-principal`（格式 `dev:{home_id}:{sn}`）；可选 `x-home-id`（若传必须与 `dev:` 中的 `home_id` 一致）；**严禁**携带 `x-openid` | **设备公用隔离**：仅允许访问该设备自身的 `device_public` 线程、本档位私有轨迹，以及 `GET /v1/memory/public` 与 `POST /v1/memory/public/recall` 中的 `home` 作用域公共记忆（只读，仅 `device_aliases`/`clarification_defaults`，4 类个人项置空、`media_matched: false`）；物理隔离一切 `usr:*` 数据，禁止一切记忆写入与私有记忆读取 |

**请求头格式校验规则**：
- `Content-Type`：带 JSON 请求体的 `POST` / `PUT` / `PATCH` 请求必传 `application/json`。
- `x-openid`：非空字符串，长度 `1..=512`，无首尾空白与控制字符；服务端做 SHA-256 摘要生成 `owner_id`（`usr:<64位小写hex>`）。
- `x-home-id`：非空字符串，长度 `1..=256`，无首尾空白与控制字符，与 `owner_id` 共同构成数据隔离分区。
- `x-device-principal`：格式严格为 `dev:{home_id}:{sn}`（总长 `<= 256`，`home_id` 与 `sn` 均非空且 `<= 128` 字节，无空白与控制字符）。
- `x-session-source`（可选）：枚举 `client` | `voice` | `audio` | `speaker`。传 `voice` / `audio` / `speaker` 时启用 **A36/A37 语音设备会话长期记忆只读门控**——允许正常写入公共/私有对话轮次与 `public_refs` 接力句柄、正常调用全部上下文与长期记忆只读召回接口，但自动对话写入强制跳过长期记忆提取（`manage_memory = 0`）、严禁向已存在的非语音线程（`threadType = "default" | "agent"`）混写语音消息（违规返回 `400 immutable_thread_type`）、`PUT /v1/threads` 默认创建 `threadType = "voice"` 线程，且显式调用 `PUT/DELETE /v1/memory/{public,private}` 直接返回 `403 forbidden`。
- `x-device-id`（可选）：设备唯一标识（长度 `1..=128`，无首尾空白与控制字符），在创建或首次追加语音线程时自动绑定至 `public_threads.device_id`（响应字段 `deviceId`）。
- **单值约束**：上述鉴权与会话来源 Header **每个均只能出现一次**，重复、缺失、首尾空白或非法组合均 fail-closed 返回 `403 forbidden`。

**公共记忆双作用域规则（严格限定 6 类：`home` vs `user`）**：
- **家庭级（`scope_type = "home"`，存储归属 `__home__`）**：`device_aliases`、`clarification_defaults`。同家庭下所有已认证用户、未过声纹语音与公共设备均可通过 `GET /v1/memory/public` 与 `POST /v1/memory/public/recall` 只读消费；显式 `PUT/DELETE /v1/memory/public` 仅限 `verified` + `public_writer = true`（`master-agent`），而 `POST /v1/messages`（`verified` + `manage_memory: true`）自动维护面向全部 Agent 开放并按 `home_id` 跨 Agent 串行防竞争。
- **个人级（`scope_type = "user"`，存储归属 `usr:<hex>`）**：`media_preferences`、`volume_preference`、`locale_preference`、`reply_preferences`。仅限对应 `verified` 用户本人访问（非 `verified` 档位在 `public/recall` 中强制返回空数组/空列表且不返回对应 `revisions` 键）；显式 CRUD 仅限 `public_writer = true`，对话自动维护面向全部 `verified` Agent。

---

### 1.4 通用协议约定（JSON 风格、分档限流与错误码）

- **JSON 字段命名约定**：
  - **公共会话线程与私有轨迹接口**（`/v1/threads`、`/v1/threads/*`、`/v1/private-entries`）统一采用 **`camelCase`**。
  - **对话写入、上下文/记忆召回与统一双表记忆 CRUD 接口**（`/v1/messages`、`/v1/context/*`、`/v1/memory/public*`、`/v1/memory/private*`）统一采用 **`snake_case`**。
  - **合规擦除接口**（`/v1/admin/subjects/{owner_id}:purge`）同时兼容 `camelCase` 与 `snake_case` 字段别名。
- **严格字段校验**：所有请求结构体（含 JSON Body 与 URL Query）均启用 `deny_unknown_fields`，传入未定义字段直接返回 `422 invalid_request`（Body 反序列化失败）或 `400 invalid_query`（URL Query 非法）。
- **分档请求体大小上限**：
  - **常规 / 查询 / 删除 / 认知召回 / 管理接口**：上限 **`96 KiB`**；
  - **富载荷接口**（`/v1/threads`、`/v1/private-entries`、`/v1/memory/public`、`/v1/memory/private`）：上限 **`2 MiB`**（内部单字段如 `payload` 上限 `256 KiB`，`preferences` 上限 `64 KiB`，公共记忆 `value` 与显式私有记忆纯文本 `text` 上限均为 `16 KiB`）。超出返回 `413 body_too_large`。
- **请求总超时**：由服务端 `request_timeout_ms` 控制（默认 `30000` ms），超时返回 `504 deadline_exceeded`。
- **统一 JSON 错误响应格式**（包括 Body、Query、Path 解析失败均返回统一 JSON 信封）：

```json
{
  "error": {
    "code": "invalid_request"
  }
}
```

| HTTP 状态码 | 典型 `error.code` | 含义与处理建议 |
| :---: | :--- | :--- |
| `400` | `invalid_request` / `invalid_query` / `invalid_path` / `invalid_scope` / `invalid_thread_id` / `invalid_thread_type` / `immutable_thread_type` / `invalid_cursor` / `invalid_message` / `invalid_messages` / `invalid_message_id` / `invalid_turn_id` / `invalid_public_refs` / `invalid_lang` / `invalid_limit` / `invalid_offset` / `invalid_entry_scope` / `invalid_entry_kind` / `invalid_expiry` / `unsupported_public_category` / `invalid_singleton_memory_key` / `invalid_public_memory_value` / `invalid_memory_text` / `memory_text_too_large` / `invalid_validity_date` / `invalid_recall_triggers` / `missing_private_memory_selector` / `offset_and_before_mutually_exclusive` / `cannot_regenerate_message` / `raw_openid_mismatch` | 参数校验失败，请检查字段名（注意 `camelCase` / `snake_case`）、6 类公共分类白名单、纯文本要求或互斥约束 |
| `403` | `forbidden` | 鉴权 Header 缺失/非法、UID 不在白名单、安全档位不足、跨 Agent 越权、或非 `public_writer` 尝试写入公共线程/公共记忆 |
| `404` | `not_found` | 目标 `thread_id`、`turn_id`、`message_id`、`memory_id`、`beforeMessageId` 或路径动作不存在 |
| `409` | `idempotency_conflict` / `revision_conflict` / `tombstone_conflict` / `already_exists` / `turn_must_start_with_user` / `partition_busy` | 幂等键载荷不一致、CAS `expected_revision` 冲突、墓碑期重建冲突、主键已存在或写分区短暂繁忙 |
| `413` | `body_too_large` | 请求体超过对应路由限流上限（`96 KiB` 或 `2 MiB`） |
| `415` | `unsupported_media_type` | `Content-Type` 非 `application/json` |
| `422` | `invalid_request` | JSON 请求体反序列化失败（含触发 `deny_unknown_fields` 传入未定义字段，或私有记忆 `text` 误传非字符串 JSON 对象） |
| `429` | `capacity_exceeded` | 超出单轮 64 KiB、线程 256 条私有轨迹、临时会话 32 条/64 会话，或写连接短暂繁忙 |
| `502` | `model_unavailable` / `invalid_model_output` | 底层模型不可用或输出异常（召回接口自动降级返回 `200` 而非 `502`） |
| `503` | `storage_unavailable` / `dependency_unavailable` | 存储不可用或 `/healthz?ready=true` 探针检测模型 Socket 不可达 |
| `504` | `deadline_exceeded` | 触发服务端全局 `request_timeout_ms` 超时 |

---

### 1.5 多语言支持与 `lang` 参数统一解析规范

服务全面支持 **6 种语言**：简体中文（`zh-Hans`）、英语（`en`）、德语（`de`）、意大利语（`it`）、法语（`fr`）、西班牙语（`es`），并兼容常见 BCP-47 变体自动归一化（如 `zh`/`zh-CN`/`zh-SG` → `zh-Hans`，`en-US` → `en`，`de-DE` → `de`，`it-IT` → `it`，`fr-FR` → `fr`，`es-MX` → `es`）。

- **三层确定性解析优先级（`resolve_api_lang`）**：
  1. **显式 `lang`**：调用方显式传入的合法语言码优先级最高（非法码统一返回 `400 invalid_lang`）；
  2. **轻量文本语言探针（`detect_text_lang`）**：未传入 `lang` 时，基于 CJK 字符直判、独有/语境共享变音符、法/意省略符剥离、独占/共享高频词矩阵与词缀形态学对 `content`/`query` 自动识别；
  3. **默认降级为 `en`**：当输入为纯设备编号/数字/中性短串导致探针返回 `None` 时，统一降级按 `en` 处理。
- **按语言路由的分词与词干流水线**：`zh-Hans` 采用 CJK 双字切分（bigram）+ 拉丁词元；`en`/`de`/`it`/`fr`/`es` 采用 **5 步拉丁归一化流水线**（NFKC/小写/德语 `ß` 展开与变音折叠 → 标点切分 → 停用词过滤 → `rust-stemmers` Snowball 词干化 → 去重词干集合）。
- **系统提示词版本与语种配置（`service.toml` `[model]` 节）**：
  - `prompt_version`：`"v2"`（默认，启用通用中英双语提示词 `prompts/v2/*.md` 与 `prompts/v2/en/*.md`）；
  - `prompt_language`：`"auto"`（推荐，中文走中文提示词、其余 5 语走英文提示词）、`"zh"` 或 `"en"`。
- **服务端多层容错与自愈重试保障**：内置畸形 JSON 修复、语义后处理兜底（缺核心字段的 `update` 自动降级为 `delete`、自然语言 locale 与音量规范化、永久记忆防覆写保护）以及带结构化诊断与温度递增（`0.0 → 0.15 → 0.30`）的重试引擎。

---

## 2. API 接口总表

下表涵盖服务暴露的**全部 21 个接口**（按业务职责分组，底层记忆统一收敛于 `/v1/memory/public` 与 `/v1/memory/private` 两张表），调用方可根据「**主要调用方**」与「**适用 Socket & 权限**」快速定位自己需要对接的接口：

| # | 分类 | Method & Path | 主要调用方 | 适用 Socket & 权限 | 允许安全档位 | 体上限 | 核心职责 |
| :-: | :--- | :--- | :--- | :--- | :---: | :---: | :--- |
| 1 | **健康检查** | `GET /healthz` | 运维 / 探活脚本 | 全部 Socket（无需鉴权） | 无需鉴权 | - | 存活探针；带 `?ready=true` 时校验 SQLite 与模型 UDS 就绪状态 |
| 2 | **公共会话线程** | `GET /v1/threads` | Uliya App（经 `master-agent`） / 各 Agent | 全部 Agent Socket（只读） | 全部三档 | 2 MiB | 按 `lastActivatedAtMs` 倒序游标分页查询当前安全档位线程列表 |
| 3 | **公共会话线程** | `PUT /v1/threads` | Uliya App（经 `master-agent`） | **仅 `public_writer`** | 全部三档 | 2 MiB | 创建或更新公共线程元数据（标题、置顶专家、偏好；保护 `voice`/`audio` 类型不可变更） |
| 4 | **公共会话线程** | `DELETE /v1/threads/{thread_id}` | Uliya App（经 `master-agent`） | **仅 `public_writer`** | 全部三档 | 96 KiB | 幂等级联删除单个线程及其公开消息、认知对话与摘要（保留跨线程长期记忆） |
| 5 | **公共会话消息** | `GET /v1/threads/{thread_id}/messages` | Uliya App（经 `master-agent`） / 各 Agent | 全部 Agent Socket（只读） | 全部三档 | 96 KiB | 严格按 `(created_at_ms, ordinal, message_id)` 分页拉取线程公开消息（支持 `beforeMessageId`） |
| 6 | **对话与轨迹写入** | `POST /v1/messages` | `master-agent` / `ha_agent` / `uclaw` | 全部 Agent Socket | `verified` 全功能；非 `verified` 仅 `public_writer` | 2 MiB | 统一通过 `messages` 消息列表（`1..=64` 条单事务原子落库，单条消息亦传单元素数组，支持 `user`/`tool`/`assistant`）写入对话；`verified` + `manage_memory: true` 对全部 Agent 统一触发「公共优先 → 私有回退」记忆维护与 `autoDream`，`public_writer` 同步受 `[maintenance].summary_enabled` 控制触发滚动摘要并支持挂载 `public_refs` |
| 7 | **对话与轨迹读写** | `GET /v1/private-entries` | `master-agent` / `ha_agent` / `uclaw` | 全部 Agent Socket（锁本 Agent） | 全部三档 | 2 MiB | 按 `threadId` 或 `ephemeralSessionId` 查询本 Agent 活跃未过期自由结构 JSON 轨迹（支持 `limit` 与 `entryKinds` 过滤） |
| 8 | **对话与轨迹读写** | `POST /v1/private-entries` | `master-agent` / `ha_agent` / `uclaw` | 全部 Agent Socket（锁本 Agent） | 全部三档 | 2 MiB | 写入自由结构 JSON 私有轨迹（支持 `threadId` 或 30 分钟 TTL `ephemeralSessionId`），传 `clear: true` 按条件清理 |
| 9 | **上下文召回** | `POST /v1/context/public` | `master-agent` / `ha_agent` / `uclaw` | 全部 Agent Socket（只读） | 仅 `verified` | 96 KiB | 召回公共滚动摘要（压缩阈值由 `[maintenance].summary_max_bytes` 动态配置，默认 4 KB）+ 最近 2 轮公开对话（无大模型开销） |
| 10 | **上下文召回** | `POST /v1/context/private/recent` | `ha_agent` / `uclaw` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 96 KiB | 召回本 Agent 最近 N 轮完整私有对话（含 `tool` 执行记录） |
| 11 | **上下文召回** | `POST /v1/context/private/search` | `uclaw` / `ha_agent` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 96 KiB | 语义/6 语日期泛词/关键词检索本 Agent 历史私有对话（支持超时与 FTS5+BM25 降级） |
| 12 | **公共记忆** | `POST /v1/memory/public/recall` | `ha_agent`（Grounding）/ `master-agent` / `uclaw` | 全部 Agent Socket（只读） | **全部三档** | 96 KiB | 毫秒级确定性召回公共记忆（`verified` 返回全 6 类；`unverified_voice`/`device_public` 仅返回 `home` 级 `device_aliases`/`clarification_defaults`，4 类个人项置空、`media_matched: false`） |
| 13 | **公共记忆** | `GET /v1/memory/public` | Uliya App（设置页）/ 全部 Agent | 全部 Agent Socket（只读） | 全部三档 | 2 MiB | 查询 6 类公共记忆（同时返回扁平 `memories`、按类聚合 `categories` 及可选 7 天 `tombstones`） |
| 14 | **公共记忆** | `PUT /v1/memory/public` | `master-agent`（含代理 Uliya App） | **仅 `public_writer`** | 仅 `verified` | 2 MiB | 新增或按 `memory_id`/`(category, memory_key)` 行级 CAS 更新 6 类公共记忆 |
| 15 | **公共记忆** | `DELETE /v1/memory/public` | `master-agent`（含代理 Uliya App） | **仅 `public_writer`** | 仅 `verified` | 2 MiB | 按 `?memory_id=...` 幂等逻辑删除（保留 7 天墓碑），或传 `?all=true` 清空公共记忆并推进屏障 |
| 16 | **私有记忆** | `POST /v1/memory/private/recall` | `uclaw` / `ha_agent` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 96 KiB | 召回本 Agent 统一私有记忆（含自动提取与显式写入，Top 5，支持超时、直绕与 BM25F+热度降级） |
| 17 | **私有记忆** | `GET /v1/memory/private` | `uclaw`（含 `MEMORY.md`）/ `ha_agent` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 2 MiB | 查询本 Agent 统一私有记忆（按 `id`/`namespace`/`memory_key` 过滤，返回 `revision`/`memories`/`content_bytes`/`limits`） |
| 18 | **私有记忆** | `PUT /v1/memory/private` | `uclaw`（`kruntime` `MEMORY.md`）/ `ha_agent` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 2 MiB | 新增（省略选择器自动生成 `pm_<uuid>`）或按 `id`/`(namespace, memory_key)` CAS 更新纯文本私有记忆 |
| 19 | **私有记忆** | `DELETE /v1/memory/private` | `uclaw` / `ha_agent` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 2 MiB | 按 `?id=...`、`?namespace=...&memory_key=...` 幂等删除，或传 `?all=true` 清空并推进屏障 |
| 20 | **融合视图召回** | `POST /v1/recall/fused` | `uclaw` / `ha_agent` / `master-agent` | 全部 Agent Socket（锁本 Agent） | 仅 `verified` | 96 KiB | **零大模型并发融合视图**（`< 5ms`）：单次并发返回 `recent_turns` + 6 类 `public_memory` + 降级 `private_memory` + 降级去重 `private_context` |
| 21 | **运维合规擦除** | `POST /v1/admin/subjects/{owner_id}:purge` | 运维 / 账号治理端 | **仅 Admin Socket** | 无需业务头 | 96 KiB | 合规擦除：按 `owner_id` 物理清除用户或设备跨全家庭/指定家庭的全部数据 |

---

## 3. 逐接口详细说明

以下示例中统一用 `$SOCK` 表示对应 Agent 的 UDS 路径（如 `/run/agent-session/master.sock`），用如下公共 Header 简写（以 `verified` 档位为例；若为 `unverified_voice` 或 `device_public`，按 [1.3 节](#13-三档主体安全分级与必传请求头) 替换对应 Header 即可）：

```bash
HEADERS=(
  -H "Content-Type: application/json"
  -H "x-subject-kind: user"
  -H "x-speaker-verification: verified"
  -H "x-openid: openid-alice-001"
  -H "x-home-id: home-1001"
)
```

---

### 3.1 健康检查与就绪探针（1 个）

#### 1) `GET /healthz`（支持 `?ready=true`）
- **主要调用方**：运维监控 / systemd / 容器健康检查脚本（全部 Socket 可用，无需鉴权 Header）。
- **作用**：默认作为存活探针（Liveness）确认进程在线；传入 `?ready=true` 时作为就绪探针（Readiness），校验 SQLite 可读且 200ms 内可连通底层模型服务 UDS（不触发模型推理）。
- **调用示例**：
```bash
# 存活检查
curl --unix-socket "$SOCK" http://localhost/healthz

# 就绪检查（含 SQLite + 模型 UDS）
curl --unix-socket "$SOCK" "http://localhost/healthz?ready=true"
```
- **返回示例**（`200 OK`）：
```json
// GET /healthz
{"status": "ok"}

// GET /healthz?ready=true
{
  "status": "ready",
  "storage": "ready",
  "model_transport_ready": true,
  "model_inference_checked": false
}
```
> 若 `?ready=true` 检测数据库不可读或模型 Socket 不可达，返回 `503 {"error":{"code":"dependency_unavailable"}}`。

---

### 3.2 公共会话线程与消息读写接口（4 个，服务 Uliya App 与各 Agent）

本组接口统一采用 **`camelCase`** JSON 契约，支持全部三档安全分级并按当前 `security_tier` 强隔离。**写/删接口仅允许 `public_writer`（`master-agent`）调用**，只读接口允许全部已鉴权 Agent 调用。

#### 2) `GET /v1/threads`
- **主要调用方**：Uliya App（侧边栏会话列表分页，经由 `master-agent` 调用）；各 Agent 只读查询。
- **权限与限流**：全部已鉴权 Agent（只读）；支持全部三档安全分级；仅返回当前 `security_tier` 下的线程。
- **作用**：按 `(lastActivatedAtMs DESC, threadId DESC)` 稳定游标分页查询公共线程列表。
- **Query 参数**：`limit`（默认 `20`，范围 `1..=100`）、`cursor`（上一页 `nextCursor`，格式 `{lastActivatedAtMs}:{threadId}`）、`threadType`（`default` / `voice` / `agent` / `audio`）、`excludeVoice`（可选 `boolean`，传 `true` 时排除 `voice` 与 `audio` 线程，供 Uliya / 已登录 HDMI 客户端展示纯净客户端会话列表）、`deviceId`（可选 `string`，按绑定音箱/终端设备 ID 精确筛选线程）、`deletedSinceSeq`（可选 `integer >= 0`，增量拉取已删除线程墓碑列表供跨组件级联清理）、`homeId`（可选，须与鉴权头一致）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  "http://localhost/v1/threads?limit=20&threadType=default"
```
- **返回示例**（`200 OK`）：
```json
{
  "threads": [
    {
      "threadId": "thr-app-001",
      "ownerId": "usr:3f1a...",
      "homeId": "home-1001",
      "subjectKind": "user",
      "securityTier": "verified",
      "threadType": "default",
      "title": "周末出行安排",
      "pinnedExpertId": "uclaw",
      "preferences": {"ttsAutoPlay": false},
      "contentRevision": 2,
      "mutationRevision": 0,
      "createdAtMs": 1797500000000,
      "updatedAtMs": 1797500012000,
      "lastActivatedAtMs": 1797500012000
    }
  ],
  "nextCursor": "1797500012000:thr-app-001",
  "hasMore": false
}
```

#### 3) `PUT /v1/threads`
- **主要调用方**：Uliya App（新建对话或更新标题/置顶专家/偏好，经由 `master-agent` 调用）。
- **权限与限流**：仅 `public_writer`；支持全部三档安全分级；请求体上限 `2 MiB`。
- **作用**：合并创建与更新（Upsert）：
  - 若 `threadId` 省略或尚不存在，则创建新线程并永久绑定当前 `securityTier`；
  - 若 `threadId` 已存在且同档位，则按传入字段更新 `title`、`pinnedExpertId`、`preferences`、`threadType`（`voice`/`audio` 不可更改或转入，违规返回 `400 immutable_thread_type`）与 `touchActivated`；支持显式传 `null` 清空可选字段。
- **请求参数**：

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `threadId` | `string` | 否 | 省略时服务端自动生成 `thr_<uuid>`；长度 `1..=256`，禁止 `/`, `\`, `?`, `#` 与控制字符 |
| `homeId` | `string` | 否 | 若传须与鉴权头一致 |
| `threadType` | `string` | 否 | 新建默认 `"default"`（当 `x-session-source: voice` 时默认 `"voice"`；枚举 `default` / `voice` / `agent` / `audio`）；更新时仅允许 `default` ↔ `agent` |
| `deviceId` | `string \| null` | 否 | 绑定的终端/音箱设备标识（`<= 128` 字节，省略时若请求头含 `x-device-id` 则自动填充；非空时在 `PublicThread` 响应中输出 `deviceId`） |
| `title` | `string \| null` | 否 | 线程标题（`<= 512` 字节）；传 `null` 清空 |
| `pinnedExpertId` | `string \| null` | 否 | 置顶专家标识（如 `"ha_agent"` / `"uclaw"`）；传 `null` 取消置顶 |
| `preferences` | `object \| null` | 否 | 线程级偏好 JSON 对象（`<= 64 KiB`）；传 `null` 重置为 `{}` |
| `touchActivated` | `boolean` | 否 | 为 `true` 时将 `lastActivatedAtMs` 推进至当前时间 |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X PUT http://localhost/v1/threads \
  -d '{
    "threadId": "thr-app-001",
    "threadType": "default",
    "title": "上海高铁出行计划",
    "pinnedExpertId": "uclaw",
    "touchActivated": true
  }'
```
- **返回示例**（`200 OK`）：返回创建或更新后的完整 `PublicThread` 对象。

#### 4) `DELETE /v1/threads/{thread_id}`
- **主要调用方**：Uliya App（删除单个会话，经由 `master-agent` 调用）。
- **权限与限流**：仅 `public_writer`；支持全部三档安全分级；Query 可选 `homeId`。
- **作用**：单点幂等级联删除单个线程及其四层关联会话数据——公开线程与消息（`public_threads`/`public_thread_messages`）、认知对话（`turns`/`private_messages`/`public_messages`）、4 KB 滚动摘要（`summaries`）、全部 Agent 绑定该线程的自由私有轨迹（`agent_private_entries`）及该线程在途后台任务（自动置为 `canceled`），并写入 `thread_deletions` 持久化删除序号；**保留**跨线程长期公共与私有记忆。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X DELETE http://localhost/v1/threads/thr-app-001
```
- **返回示例**（`200 OK`）：`{"threadId": "thr-app-001", "deleted": true}`（不存在时幂等返回 `"deleted": false`）。

#### 5) `GET /v1/threads/{thread_id}/messages`
- **主要调用方**：Uliya App（聊天页首次加载与向上翻页加载更早历史消息，经由 `master-agent` 调用）；各 Agent 只读查询。
- **权限与限流**：全部已鉴权 Agent（只读）；支持全部三档安全分级。
- **作用**：严格按 `(created_at_ms, ordinal, message_id)` 复合序分页拉取线程公开消息，同时返回 `contentRevision`、`mutationRevision` 与总条数 `total`。
- **Query 参数**：`limit`（默认 `50`，`1..=200`）、`offset`（默认 `0`，不可与 `beforeMessageId` 并用）、`order`（`"asc"` 或 `"desc"`）、`beforeMessageId`（锚点消息 ID，推荐向上翻页使用）、`homeId`（可选）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  "http://localhost/v1/threads/thr-app-001/messages?limit=30&order=asc&beforeMessageId=msg-u-010"
```
- **返回示例**（`200 OK`）：
```json
{
  "threadId": "thr-app-001",
  "contentRevision": 4,
  "mutationRevision": 0,
  "messages": [
    {
      "messageSeq": 1,
      "messageId": "msg-u-001",
      "threadId": "thr-app-001",
      "turnId": "turn-001",
      "role": "user",
      "messageKind": "turn",
      "ordinal": 0,
      "sourceUserMessageId": null,
      "producerAgentId": "master-agent",
      "executedAgents": [],
      "contentText": "周六去上海天气怎么样？",
      "blocks": [],
      "publicRefs": [],
      "inputSnapshot": null,
      "rowRevision": 1,
      "createdAtMs": 1797500001000,
      "updatedAtMs": 1797500001000
    }
  ],
  "total": 12,
  "limit": 30,
  "offset": 0
}
```

---

### 3.3 对话消息写入与 Agent 私有轨迹接口（2 个，各业务 Agent 直接调用）

#### 6) `POST /v1/messages`（统一对话写入：`messages` 消息列表单事务原子写入）
- **主要调用方**：`master-agent`（公开对话落库，自动镜像至公共线程表）、`ha_agent` 与 `uclaw`（写入自身私有对话以触发记忆维护与历史检索）。
- **权限与限流**：全部已鉴权 Agent；`snake_case`（开启 `deny_unknown_fields`，传入已废弃的 `message` 单条字段或 `ordinal` 字段将直接返回 `422`）；请求体上限 **`2 MiB`**。
  - **`verified` 档位**：写入认知对话表与 FTS5 索引（`public_writer` 同时自动创建/镜像至 `public_threads` 与 `public_thread_messages`；若携带 `x-session-source: voice|audio|speaker` 指向已存在的 `default`/`agent` 线程则返回 `400 immutable_thread_type`），并按 `manage_memory` 决定是否入队后台记忆与摘要任务；
  - **`unverified_voice` / `device_public` 档位**：仅允许 `public_writer` 写入（其余 Agent 返回 `403 forbidden`），仅落库当前档位的 `public_threads` / `public_thread_messages`（拒绝 `role = "tool"`，返回 `400 invalid_role`），绝不进入认知表与记忆提取流水线。
- **统一 `messages` 消息列表写入机制（`1..=64` 条，单事务原子写入）**：
  1. 服务端仅接受 `messages` 数组方式写入：既支持一次请求提交完整一轮（如 `[user, tool..., assistant]`）或多轮有序消息，也支持流式场景每次传入单元素数组 `messages: [{...}]`；
  2. 服务端在**同一个 SQLite 写事务**内按数组顺序完成全部校验、幂等去重、主表与 FTS5 索引写入（任一条非法或幂等冲突则整批原子回滚，绝不残留半轮脏数据；同轮内消息先后顺序由数组顺序与全局单调自增 `seq` 唯一确定）；
  3. **完整轮次提交的记忆提取优势（推荐）**：当整轮 `[user, tool..., assistant]` 一次性通过 `messages` 原子落盘后，服务端按 `turn_id` 自动合并后台任务（每个 `turn_id` 仅入队 1 个 `summary` 任务，每条 `user` 消息的 `memory` 提取任务认领时**必然能同时读到同轮已落库的 `user` 原话、摘要化 `tool` 与 `assistant` 回复**，避免分步写 `user` 时 `assistant` 尚未到达导致指代选项或具名方案缺失）；
  4. 若 `messages` 为空数组 `[]` 或超过 `64` 条，返回 `400 invalid_messages`。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 会话线程 ID，长度 `1..=256`，不可含控制字符 |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，必须等于当前 Socket 绑定的 `agent_id` |
| `lang` | `string` | 否 | 自动探测 → `default_lang` | 顶层可选语言码（6 语及 BCP-47 变体）；与子项 `messages[i].lang` 同时传入且不一致时返回 `400 invalid_lang` |
| `manage_memory` | `boolean` | 否 | `true` | 是否由服务自动托管本批对话的记忆与摘要维护：`true` 时对**全部 `verified` Agent 统一触发「公共优先 → 私有回退」记忆维护与 `autoDream`**，并在 `[maintenance].summary_enabled = true` 时为 `public_writer` 触发滚动摘要；`false` 时**仅做对话落库与 FTS5 索引**，跳过记忆/摘要入队并排除出 `autoDream` |
| `public_refs` | `array<object>` | 否 | `null` | **仅限 `public_writer` 可传**（非 `public_writer` 传入返回 `403 forbidden`）：挂载本轮脱敏跨模式接力句柄（最多 8 项，含 `ref_id`/`kind`/`label` 等，单条序列化 `<= 4 KiB`）；自动挂载到批内**最后一条非 `tool` 消息**上 |
| `messages` | `array<MessageInput>` | 是 | - | **有序消息列表**，长度 **`1..=64`**（单条消息写入亦传长度 `1` 的数组），按数组顺序在同一 SQLite 事务内原子落盘；元素结构见下方 `MessageInput` |

**`MessageInput` 消息元素字段（`messages[i]`）**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `message_id` | `string` | 是 | - | 消息唯一幂等 ID，长度 `1..=256`。相同 `(scope, message_id)` 且载荷一致返回 `duplicate: true`；载荷不一致返回 `409 idempotency_conflict` |
| `turn_id` | `string` | 是 | - | 轮次唯一标识，非空、`<= 128` UTF-8 字节、无空白与控制字符。同一轮次的 `user / tool / assistant` 必须共享相同 `turn_id` |
| `role` | `string` | 是 | - | 必须明确指明消息角色：`"user"` / `"tool"` / `"assistant"` |
| `content` | `string` | 是 | - | 消息正文，去空白后不可为空；单条最大 `16384` 字节（16 KiB），同一 `turn_id` 下累计总正文最大 `65536` 字节（64 KiB） |
| `lang` | `string` | 否 | 继承顶层 `lang` 或自动探测 | 可选单条语言码；若与顶层 `lang` 均未传，按该条文本自动探测并写入 FTS5 词干索引 |

**`role` 三种角色语义与 `turn_id` 轮次维护规则**：

| `role` | 轮次位置与边界规则 | 落盘与视图可见性 | 后台异步任务触发 |
| :--- | :--- | :--- | :--- |
| **`user`** | **开启或续写指定 `turn_id`**（`completed: false`）。每个 `turn_id` 首条消息必须为 `user`（同批首次开启某 `turn_id` 时亦须 `user` 在前）。 | 写入 `private_messages` + FTS5 索引；若为 `public_writer`（`master-agent`），同步写入 `public_messages` 与公共线程表。 | `manage_memory: true` 时入队该消息的 `memory` 任务（按 `home_id` 跨 Agent 串行），**全部 Agent 统一先走公共记忆前置过滤与提取**，未命中公共变更则回退至本 Agent 私有记忆提取（同时读取同轮已落库的 `assistant` 作只读背景）与 `autoDream`。 |
| **`tool`** | **轮次中间过程**，归属于同一 `turn_id`；若该 `turn_id` 尚无 `user`，返回 `409 turn_must_start_with_user`。 | 写入 `private_messages` + FTS5 索引；**不写入 `public_messages`**（公共上下文与私有记忆提取均自动隔离原始 `tool` 大负载）。 | 不结束轮次（`completed: false`），不单独入队 `memory` 或 `summary`。 |
| **`assistant`** | 归属于同一 `turn_id`；若尚无 `user`，返回 `409 turn_must_start_with_user`。写入即推进完成态（`completed: true`）；同一 `turn_id` 可继续追加 `assistant`。 | 写入 `private_messages` + FTS5 索引；若为 `public_writer`，同步写入 `public_messages` 与公共线程表。 | 若为 `public_writer`、`manage_memory: true` 且 `[maintenance].summary_enabled = true`，入队该 `turn_id` 的 `summary` 精炼任务（同批同 `turn_id` 自动合并为 1 个任务）；同轮提取按单次消息 Token 预算（4096 档 `1250` tokens）自动分段顺序提取，超长 `assistant` 续片支持作为独立批次提取其中已锚定的用户事实，绝不暴力截尾。 |

- **调用示例 A（推荐：`messages` 一次性原子写入完整一轮 `user → tool → assistant`）**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}"   -X POST http://localhost/v1/messages   -d '{
    "thread_id": "thread-20261229-01",
    "lang": "zh-Hans",
    "manage_memory": true,
    "messages": [
      {
        "message_id": "uclaw-msg-001",
        "turn_id": "uclaw-turn-001",
        "role": "user",
        "content": "帮我预订刚才说的周日莫干山民宿方案B，顺便记一下我对芝麻严重过敏。"
      },
      {
        "message_id": "uclaw-msg-002",
        "turn_id": "uclaw-turn-001",
        "role": "tool",
        "content": "booking.reserve(plan="B", destination="莫干山竹海民宿", day="Sunday") => confirmed"
      },
      {
        "message_id": "uclaw-msg-003",
        "turn_id": "uclaw-turn-001",
        "role": "assistant",
        "content": "已为您确认预订周日莫干山竹海民宿（方案B），并记下您的芝麻严重过敏禁忌。"
      }
    ]
  }'
```
- **返回示例 A（`200 OK`）**：
```json
{
  "count": 3,
  "message_seq": 103,
  "duplicate": false,
  "completed": true,
  "memory_extracted": false,
  "results": [
    {
      "message_seq": 101,
      "duplicate": false,
      "completed": false,
      "memory_extracted": false
    },
    {
      "message_seq": 102,
      "duplicate": false,
      "completed": false,
      "memory_extracted": false
    },
    {
      "message_seq": 103,
      "duplicate": false,
      "completed": true,
      "memory_extracted": false
    }
  ]
}
```
> **返回字段说明**：`count` 为本批处理消息总数；`message_seq` 为批内最后一条消息的全局单调存储序号；`duplicate` 仅当批内**全部**消息均为幂等重复重放时为 `true`；`completed` 为批内最后一条消息落库后的轮次完成态；`results` 按输入数组顺序逐条返回对应的 `{message_seq, duplicate, completed, memory_extracted}`。

- **调用示例 B（单条消息分步写入：传入单元素 `messages` 数组）**：
```bash
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}"   -X POST http://localhost/v1/messages   -d '{
    "thread_id": "thread-20261229-01",
    "messages": [
      {
        "message_id": "ha-msg-001",
        "turn_id": "ha-turn-001",
        "role": "user",
        "content": "把宝宝房的空调打开调到26度",
        "lang": "zh-Hans"
      }
    ]
  }'
```
- **返回示例 B（`200 OK`）**：
```json
{
  "count": 1,
  "message_seq": 104,
  "duplicate": false,
  "completed": false,
  "memory_extracted": false,
  "results": [
    {
      "message_seq": 104,
      "duplicate": false,
      "completed": false,
      "memory_extracted": false
    }
  ]
}
```

#### 7) `GET /v1/private-entries`（查询本 Agent 活跃自由结构 JSON 轨迹）
- **主要调用方**：`master-agent` / `ha_agent` / `uclaw`（读取当前线程或 30 分钟免线程临时会话下尚未作废、尚未过期的自由结构 JSON 运行轨迹）。
- **权限与限流**：全部已鉴权 Agent（强制锁定 `agent_id = 当前 Socket`）；支持全部三档安全分级；Query 参数采用 `camelCase`。
- **作用**：按五元组 `(owner_id, home_id, security_tier, agent_id, scope_key)` 隔离查询最近 `limit` 条活跃私有轨迹，按 `entrySeq` 正序返回（绑定线程模式下若线程属于其他安全档位返回 `403 forbidden`，线程不存在则返回空数组 `[]`）。
- **Query 参数**：

| 参数 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `homeId` | `string` | 否 | 请求头值 | 若传须与鉴权头一致 |
| `agentId` | `string` | 否 | Socket 绑定值 | 若传须与当前 Socket 一致 |
| `threadId` | `string` | 二选一 | - | 目标公共线程 ID（与 `ephemeralSessionId` 互斥） |
| `ephemeralSessionId` | `string` | 二选一 | - | 无线程临时会话 ID（`1..=128` 字节，与 `threadId` 互斥） |
| `limit` | `integer` | 否 | `50` | 返回最近轨迹条数，范围 `1..=256` |
| `entryKinds` | `string` | 否 | 全部 | 逗号分隔的轨迹类型过滤列表（如 `plan,tool_trace`，最多 32 种） |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  "http://localhost/v1/private-entries?ephemeralSessionId=voice-ephem-20261218-01&limit=20&entryKinds=clarification_draft"
```
- **返回示例**（`200 OK`）：
```json
{
  "scopeKey": "ephemeral:voice-ephem-20261218-01",
  "entries": [
    {
      "entrySeq": 15,
      "scopeKey": "ephemeral:voice-ephem-20261218-01",
      "threadId": null,
      "agentId": "ha_agent",
      "parentTurnId": "ha-turn-010",
      "parentMessageId": null,
      "subTaskId": null,
      "entryKind": "clarification_draft",
      "payload": {
        "intent": "climate.set_temperature",
        "candidateEntities": ["climate.master_bedroom", "climate.second_bedroom"],
        "pendingSlot": "room"
      },
      "expiresAtMs": 1797500600000,
      "createdAtMs": 1797500000000
    }
  ]
}
```

#### 8) `POST /v1/private-entries`（写入或清理本 Agent 自由结构 JSON 轨迹）
- **主要调用方**：`master-agent` / `ha_agent` / `uclaw`（写入或清理自由结构 JSON 运行轨迹，如工具调用详情、多步子任务规划、槽位澄清草稿、或无线程 30 分钟语音短会话状态）。
- **权限与限流**：全部已鉴权 Agent（强制锁定 `agent_id = 当前 Socket`）；支持全部三档安全分级；`camelCase`；请求体上限 `2 MiB`。
- **作用**：按五元组 `(owner_id, home_id, security_tier, agent_id, scope_key)` 隔离管理自由结构 JSON 轨迹：
  - **写入模式（默认 `clear: false`）**：
    - 绑定线程模式（传 `threadId`）：单线程最多保留 **256 条**（超限自动 FIFO 滚动淘汰），不可设置 `ttlMs` / `expiresAtMs`；
    - 无线程临时会话模式（传 `ephemeralSessionId`）：默认 30 分钟 TTL（最大 `1800000` ms），单临时会话上限 **32 条**，同主体同安全档位跨 Agent 活跃临时会话总上限 **64 个**（超限返回 `429 capacity_exceeded`）。
  - **清理模式（传 `clear: true`）**：按 `threadId` 或 `ephemeralSessionId` 清理当前 Agent 私有轨迹，可选按 `entryKinds`（最多 32 种）与 `parentTurnId` 精确过滤（清理模式不可同时携带写入字段 `entryKind`/`payload`/`idempotencyKey` 等）。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `clear` | `boolean` | 否 | `false` | `false` 为写入模式；`true` 为清理模式 |
| `homeId` | `string` | 否 | 请求头值 | 若传须与鉴权头一致 |
| `agentId` | `string` | 否 | Socket 绑定值 | 若传须与当前 Socket 一致 |
| `threadId` | `string` | 二选一 | - | 绑定已有公共线程 ID（与 `ephemeralSessionId` 互斥） |
| `ephemeralSessionId` | `string` | 二选一 | - | 无线程临时会话 ID（`1..=128` 字节，与 `threadId` 互斥） |
| `parentTurnId` | `string` | 写入必填 / 清理可选 | - | 所属轮次 ID |
| `parentMessageId` | `string` | 否 | `null` | 仅写入模式：关联的公开消息 ID |
| `subTaskId` | `string` | 否 | `null` | 仅写入模式：子任务 ID（`<= 128` 字节） |
| `entryKind` | `string` | 写入必填 | - | 仅写入模式：轨迹类型标签（`1..=64` 字节） |
| `payload` | `any JSON` | 写入必填 | - | 仅写入模式：自由结构 JSON 载荷（序列化后 `<= 256 KiB`） |
| `idempotencyKey` | `string` | 写入必填 | - | 仅写入模式：同作用域内幂等键（`1..=256` 字节） |
| `ttlMs` / `expiresAtMs` | `integer` | 否 | `1800000` | 仅临时会话写入模式可传（二者互斥，最大 30 分钟） |
| `entryKinds` | `string[]` | 否 | 全部 | 仅清理模式（`clear: true`）：按轨迹类型过滤（最多 32 种） |

- **调用示例（写入 & 清理）**：
```bash
# 写入临时会话轨迹
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/private-entries \
  -d '{
    "ephemeralSessionId": "voice-ephem-20261218-01",
    "parentTurnId": "ha-turn-010",
    "entryKind": "clarification_draft",
    "payload": {
      "intent": "climate.set_temperature",
      "candidateEntities": ["climate.master_bedroom", "climate.second_bedroom"],
      "pendingSlot": "room"
    },
    "idempotencyKey": "ha-turn-010:draft:1",
    "ttlMs": 600000
  }'

# 清理轨迹
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/private-entries \
  -d '{
    "clear": true,
    "ephemeralSessionId": "voice-ephem-20261218-01",
    "entryKinds": ["clarification_draft"]
  }'
```
- **返回示例**（`200 OK`）：
  - 写入返回：`{"duplicate": false, "entry": {"entrySeq": 15, "scopeKey": "ephemeral:...", ...}}`
  - 清理返回：`{"scopeKey": "ephemeral:voice-ephem-20261218-01", "deletedCount": 1}`

---

### 3.4 上下文召回接口（3 个，各业务 Agent 直接调用）

#### 9) `POST /v1/context/public`
- **主要调用方**：`master-agent`、`ha_agent`、`uclaw`（需要读取 4 KB 公共滚动摘要结构化文档 + 最近 2 轮公开对话时直接调用）。
- **权限与限流**：全部已鉴权 Agent（只读）；仅 `verified`；`snake_case`；请求体上限 `96 KiB`；不调用大模型。
- **作用**：读取指定 `thread_id` 下由 `master-agent` 维护的**公共滚动摘要（4 KB 压缩上限）+ 最近 2 轮公开对话**。
- **请求参数**：

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `thread_id` | `string` | 是 | 会话线程 ID |
| `agent_id` | `string` | 否 | 若传，须与当前 Socket 匹配 |
| `lang` | `string` | 否 | 可选语言码（支持 6 语及 BCP-47 变体；非法值返回 `400 invalid_lang`） |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/context/public \
  -d '{"thread_id": "thread-20261204-01"}'
```
- **返回示例**（`200 OK`）：
```json
{
  "summary_bytes": 168,
  "summary": {
    "document": {
      "has_sections": true,
      "version": 2,
      "summaries": [],
      "refined": [
        {
          "text": "用户计划周六09:00从苏州北站出发去上海，需要提前预约送站车辆。",
          "anchors": ["苏州北站", "上海"],
          "first_seq": 1,
          "last_seq": 2
        }
      ],
      "compression_count": 0,
      "omitted_items": 0,
      "recent_omissions": []
    },
    "text": "用户计划周六09:00从苏州北站出发去上海，需要提前预约送站车辆。",
    "through_seq": 2,
    "revision": 1,
    "updated_at_ms": 1796380123456
  },
  "summary_pending": false,
  "summary_max_bytes": 4417,
  "summary_compression_threshold_bytes": 4096,
  "recent_turns": [
    {
      "turn_id": "master-turn-001",
      "completed_at_ms": 1796380120000,
      "messages": [
        {
          "seq": 1,
          "memory_extracted": true,
          "message_id": "m-u1",
          "turn_id": "master-turn-001",
          "role": "user",
          "content": "我周六上午9点要从苏州北站坐高铁去上海，帮我查下天气。",
          "lang": "zh-Hans",
          "created_at_ms": 1796380115000
        },
        {
          "seq": 2,
          "memory_extracted": true,
          "message_id": "m-a1",
          "turn_id": "master-turn-001",
          "role": "assistant",
          "content": "周六上海多云，10~17度，建议带一件外套。",
          "lang": "zh-Hans",
          "created_at_ms": 1796380120000
        }
      ]
    }
  ],
  "degraded": false,
  "elapsed_ms": 2
}
```
> 详细接入说明见 [4.2 公共上下文召回](#42-公共上下文召回4-kb-滚动摘要--最近对话轮次)。

#### 10) `POST /v1/context/private/recent`
- **主要调用方**：`uclaw`、`ha_agent`、`master-agent`（读取本 Agent 近期完整执行历史，含 `tool` 过程）。
- **权限与限流**：全部已鉴权 Agent（仅读本 Agent）；仅 `verified`；`snake_case`；请求体上限 `96 KiB`；不调用大模型。
- **作用**：读取当前 Agent 在指定 `thread_id` 下最近 N 轮已完成的私有对话（包含 `user`、`tool`、`assistant` 完整轨迹）。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 会话线程 ID |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，须与当前 Socket 匹配 |
| `turn_count` | `integer` | 否 | `2` | 返回轮次数，范围 `1..=100` |
| `lang` | `string` | 否 | 可选 | 可选语言码（支持 6 语及 BCP-47 变体） |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/context/private/recent \
  -d '{"thread_id": "thread-20261204-01", "turn_count": 3}'
```
- **返回示例**（`200 OK`）：
```json
{
  "recent_turns": [
    {
      "turn_id": "uclaw-turn-001",
      "completed_at_ms": 1796380220000,
      "messages": [
        {
          "seq": 10,
          "memory_extracted": true,
          "message_id": "uc-u1",
          "turn_id": "uclaw-turn-001",
          "role": "user",
          "content": "查询上海周六天气",
          "lang": "zh-Hans",
          "created_at_ms": 1796380210000
        },
        {
          "seq": 11,
          "memory_extracted": false,
          "message_id": "uc-t1",
          "turn_id": "uclaw-turn-001",
          "role": "tool",
          "content": "weather_api(city=Shanghai, day=Sat) => cloudy 10-17C",
          "lang": "zh-Hans",
          "created_at_ms": 1796380215000
        },
        {
          "seq": 12,
          "memory_extracted": true,
          "message_id": "uc-a1",
          "turn_id": "uclaw-turn-001",
          "role": "assistant",
          "content": "上海周六多云，10~17度。",
          "lang": "zh-Hans",
          "created_at_ms": 1796380220000
        }
      ]
    }
  ],
  "degraded": false,
  "elapsed_ms": 1
}
```

#### 11) `POST /v1/context/private/search`
- **主要调用方**：`uclaw`、`ha_agent`、`master-agent`（用户回溯“昨天/上周/刚才说过的某件事或工具结果”时调用）。
- **权限与限流**：全部已鉴权 Agent（仅查本 Agent）；仅 `verified`；`snake_case`；请求体上限 `96 KiB`。
- **作用**：检索当前 Agent 在指定 `thread_id` 下的历史私有对话轮次；支持大模型检索规划、6 语日期泛词与单日时段/时刻解析，以及超时/直绕/异常后的 SQLite FTS5+BM25 降级检索。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 会话线程 ID |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，须与当前 Socket 匹配 |
| `query` | `string` | 是 | - | 检索查询文本，非空且 `<= 4096` 字节 |
| `lang` | `string` | 否 | 自动探测 → `en` | 可选语言码，决定日期泛词解析与 FTS5/BM25 词干语言 |
| `max_turns` | `integer` | 否 | `10` | 最大返回轮次数，范围 `1..=100` |
| `max_bytes` | `integer` | 否 | `4096` | 最大返回消息正文总字节数，范围 `1..=1048576` |
| `timeout_ms` | `integer` | 否 | `3000` | 模型最大耗时（ms）：`1..=180000` 生效；`<= 0` 直接跳过大模型走降级；缺失或非法值默认 `3000` |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/context/private/search \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "昨天下午说的耶加雪菲咖啡豆冲泡水温是多少？",
    "max_turns": 5,
    "max_bytes": 4096,
    "timeout_ms": 3000
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "plan": {
    "date_term": ["昨天下午"],
    "keywords": ["耶加雪菲咖啡豆", "冲泡水温"]
  },
  "keyword_groups": [["耶加雪菲咖啡豆"], ["冲泡水温"]],
  "turns": [
    {
      "turn_id": "uclaw-turn-008",
      "create_time": "2026-12-03T14:20:10.120+08:00",
      "messages": [
        {
          "seq": 41,
          "memory_extracted": true,
          "message_id": "uc-u8",
          "turn_id": "uclaw-turn-008",
          "role": "user",
          "content": "耶加雪菲咖啡豆冲泡水温建议92度",
          "lang": "zh-Hans",
          "created_at_ms": 1796278810120,
          "created_at": "2026-12-03T14:20:10.120+08:00"
        },
        {
          "seq": 42,
          "memory_extracted": true,
          "message_id": "uc-a8",
          "turn_id": "uclaw-turn-008",
          "role": "assistant",
          "content": "好的，已记录耶加雪菲手冲建议水温92度。",
          "lang": "zh-Hans",
          "created_at_ms": 1796278812500,
          "created_at": "2026-12-03T14:20:12.500+08:00"
        }
      ]
    }
  ],
  "messages": [
    {
      "seq": 41,
      "memory_extracted": true,
      "message_id": "uc-u8",
      "turn_id": "uclaw-turn-008",
      "role": "user",
      "content": "耶加雪菲咖啡豆冲泡水温建议92度",
      "lang": "zh-Hans",
      "created_at_ms": 1796278810120,
      "created_at": "2026-12-03T14:20:10.120+08:00"
    },
    {
      "seq": 42,
      "memory_extracted": true,
      "message_id": "uc-a8",
      "turn_id": "uclaw-turn-008",
      "role": "assistant",
      "content": "好的，已记录耶加雪菲手冲建议水温92度。",
      "lang": "zh-Hans",
      "created_at_ms": 1796278812500,
      "created_at": "2026-12-03T14:20:12.500+08:00"
    }
  ],
  "retrieval_required": true,
  "turn_count": 1,
  "content_bytes": 103,
  "max_turns": 5,
  "max_bytes": 4096,
  "limit_reason": null,
  "truncated": false,
  "degraded": false,
  "retrieval_method": "model",
  "elapsed_ms": 312
}
```
> 当发生降级时，`degraded` 为 `true`，`retrieval_method` 为 `"fts5_bm25_fallback"`，并额外返回 `"reason"`（`deadline_exceeded` / `model_bypassed` / `model_circuit_open` / `model_unavailable` / `invalid_model_output`）。详细机制见 [4.4 私有上下文召回](#44-私有上下文召回超时轮次字节控制与降级方案)。

---

### 3.5 长期记忆召回与统一双表读写接口（8 个，各业务 Agent 与设置页协同）

底层记忆统一收敛于两张表，每张表各暴露 **4 个正交接口**（全部采用 `snake_case`）：
- **公共记忆（`shared_memories`，严格 6 类设备/助手执行偏好）**：`POST /v1/memory/public/recall`、`GET /v1/memory/public`、`PUT /v1/memory/public`、`DELETE /v1/memory/public`（写/删仅限 `public_writer` + `verified`）。
- **私有记忆（`private_memories`，纯文本，无分区条数硬上限，底层基于 SQLite FTS5 按需检索）**：`POST /v1/memory/private/recall`、`GET /v1/memory/private`、`PUT /v1/memory/private`、`DELETE /v1/memory/private`（锁定 `verified` 与本 Agent；自动提取记忆与显式写入/虚拟 `.md` 记忆完全一视同仁）。

#### 12) `POST /v1/memory/public/recall`
- **主要调用方**：`ha_agent`（家居 Grounding 必调，含未过声纹语音与公共设备场景）、`master-agent`（读取回复风格与语种偏好）、`uclaw`。
- **权限与限流**：全部已鉴权 Agent（只读）；**支持全部三档安全分级**；`snake_case`；请求体上限 `96 KiB`；纯规则 `< 5ms`，不调用大模型。
- **三档安全分级响应差异（显式白名单投影）**：
  - **`verified`**：返回完整 6 类认知公共记忆（`device_aliases`/`clarification_defaults` 读自家庭级 `__home__`，其余 4 类读自个人级 `usr:<hex>`）与对应 `revisions`、`media_matched`；
  - **`unverified_voice` 与 `device_public`**：返回 HTTP `200`，**仅返回 `scope_type = "home"` 的 `device_aliases` 与 `clarification_defaults`**；其余 4 类个人项强制置空（`media_preferences` 4 个数组均为空、`volume_preference: []`、`locale_preference: []`、`reply_preferences: []`），`media_matched` 强制为 `false`，且 `revisions` 中彻底省略 4 类个人键。
- **作用**：按当前 `query` 确定性召回跨线程、跨 Agent 共享的认知公共记忆。
- **请求参数**：

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `thread_id` | `string` | 是 | 当前会话线程 ID（用于审计与 Scope 校验；公共记忆跨线程生效） |
| `agent_id` | `string` | 否 | 若传，须与当前 Socket 匹配 |
| `query` | `string` | 是 | 当前待执行的用户/任务 query，用于匹配设备别名、澄清默认及媒体触发词 |
| `lang` | `string` | 否 | 可选语言码（支持 6 语及 BCP-47 变体） |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/ha_agent.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/public/recall \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "在宝宝房播放点轻音乐，音量别太大"
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "memories": {
    "device_aliases": [
      {"id": "c0", "alias": "宝宝房", "map": "次卧", "create_time": "2026/12/01"}
    ],
    "clarification_defaults": [],
    "media_preferences": {
      "music_like": ["民谣", "轻音乐"],
      "music_dislike": ["重金属"],
      "video_like": ["科幻片"],
      "video_dislike": ["恐怖片"]
    },
    "volume_preference": [
      {"id": "c0", "defaultVolumeCap": "40", "create_time": "2026/12/01"}
    ],
    "locale_preference": [
      {"id": "c0", "locale": "zh-Hans", "create_time": "2026/11/28"}
    ],
    "reply_preferences": [
      {"id": "c0", "text": "回复尽量简短直接", "create_time": "2026/11/28"}
    ]
  },
  "revisions": {
    "device_aliases": 3,
    "media_preferences": 2,
    "volume_preference": 1,
    "locale_preference": 1,
    "reply_preferences": 1
  },
  "media_matched": true,
  "degraded": false,
  "elapsed_ms": 1
}
```
> 6 类记忆的具体含义与 `ha_agent` / `master-agent` 接入方式详见 [4.1 公共记忆召回](#41-公共记忆召回6-类认知记忆结构与客户端接入指南)。

#### 13) `GET /v1/memory/public`
- **主要调用方**：Uliya App 公共记忆设置页（经 `master-agent` 透传）、`master-agent` / `ha_agent` / `uclaw`（同步 6 类家庭/用户公共记忆、按类聚合视图及 7 天删除墓碑）。
- **权限与限流**：全部已鉴权 Agent（只读）；支持全部三档安全分级；`snake_case`。`unverified_voice` 与 `device_public` 仅可见 `scope_type = "home"`，显式查 `scope_type=user` 返回 `403`。
- **作用**：查询当前主体可见的全部 **6 类公共记忆**，一次同时返回扁平列表 `memories`、按类聚合的 `categories`（含各分类 `revision` 与 `updated_at_ms`）以及可选的 7 天保留期删除墓碑 `tombstones`。
- **Query 参数**：`home_id`（可选）、`category`（可选，6 类之一）、`scope_type`（可选 `"home"` 或 `"user"`）、`include_tombstones_since_ms`（可选，传入上次游标 `shared_memory_cursor_ms` 拉取删除墓碑，单页最多 500 条）、`tombstone_cursor`（可选，复合翻页游标 `deleted_at_ms|category|id`，截断时取上次响应的 `next_tombstone_cursor` 续页，可单独传参无需重复传 `include_tombstones_since_ms`）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  "http://localhost/v1/memory/public?scope_type=home&include_tombstones_since_ms=1797499000000"
```
- **返回示例**（`200 OK`）：
```json
{
  "memories": [
    {
      "memory_id": "shm_a1b2c3d4",
      "id": "c0",
      "category": "device_aliases",
      "scope_type": "home",
      "memory_key": "宝宝房",
      "value": {"alias": "宝宝房", "map": "次卧"},
      "create_time": "2026/12/21",
      "revision": 1,
      "updated_at_ms": 1797499500000,
      "source_agent_id": "master-agent",
      "source_turn_id": "turn-001"
    }
  ],
  "categories": [
    {
      "category": "device_aliases",
      "value": [{"id": "c0", "alias": "宝宝房", "map": "次卧", "create_time": "2026/12/21"}],
      "revision": 1,
      "updated_at_ms": 1797499500000
    }
  ],
  "tombstones": [],
  "tombstones_truncated": false,
  "next_tombstone_cursor": null,
  "shared_memory_cursor_ms": 1797499500000
}
```

#### 14) `PUT /v1/memory/public`（新增或 CAS 更新 6 类公共记忆）
- **主要调用方**：`master-agent`（唯一 `public_writer = true`，含代理 Uliya App 设置页新增/编辑公共偏好）。
- **权限与限流**：**仅 `public_writer` + `verified`**（`ha_agent` / `uclaw` 及非 `verified` 档位均返回 `403 forbidden`）；`snake_case`；请求体上限 `2 MiB`（单条 `value` 上限 `16 KiB`）。
- **6 类白名单与作用域规则**：

| 分类 (`category`) | 归属作用域 (`scope_type`) | 值结构约束 |
| :--- | :---: | :--- |
| `device_aliases` | `home` | 必填 `alias` + `map` |
| `clarification_defaults` | `home` | 必填 `command` + `clarify` |
| `media_preferences` | `user` | `music_like`/`music_dislike`/`video_like`/`video_dislike` 结构对象 |
| `volume_preference` | `user` | 单值分类，`memory_key` 若传须为 `"default"` |
| `locale_preference` | `user` | 单值分类，`memory_key` 若传须为 `"default"` |
| `reply_preferences` | `user` | 必填 `text` |

- **定位与 CAS 语义**：
  - 传入 `memory_id` 时按 ID 原位更新（不存在返回 `404`）；省略 `memory_id` 时按 `(category, memory_key)` Upsert（无 `memory_key` 时直接新建）；更新已有条目时自动刷新该条目的 `create_time` 为当日日期，确保最新修改配置在同键消歧中占优；
  - 可选 `expected_revision`：`0` 要求必须新建（若同键已存在或处于 7 天墓碑期分别返回 `409 revision_conflict` / `409 tombstone_conflict`），正整数要求精确匹配当前 `revision`。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X PUT http://localhost/v1/memory/public \
  -d '{
    "category": "device_aliases",
    "memory_key": "宝宝房",
    "value": {"alias": "宝宝房", "map": "次卧"},
    "expected_revision": 0,
    "source_turn_id": "turn-001"
  }'
```

#### 15) `DELETE /v1/memory/public`（单条墓碑删除或全量清空）
- **主要调用方**：`master-agent`（含代理 Uliya App 设置页删除单条或一键清空公共记忆）。
- **权限与限流**：**仅 `public_writer` + `verified`**；`snake_case`；参数放 Query：
  - **单条删除**：传 `?memory_id=<id>`（可选 `expected_revision`、`category`、`home_id`），幂等逻辑删除并保留 7 天墓碑；
  - **全量/分域清空**：传 `?all=true`（可选 `home_id`、`scope_type`：`user` 仅清个人级 4 类而不影响同家庭成员共享记忆、`home` 仅清家庭级 2 类、`all` 或省略则两者均清），推进对应作用域的共享屏障阻止旧对话重提公共记忆，且不取消待执行的私有记忆提取任务。
- **调用示例**：
```bash
# 单条删除（带 CAS）
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X DELETE "http://localhost/v1/memory/public?memory_id=shm_a1b2c3d4&expected_revision=1"

# 仅清空当前用户个人公共记忆（推荐设置页调用，保留家庭级共享别名/澄清）
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X DELETE "http://localhost/v1/memory/public?all=true&scope_type=user"

# 清空个人 + 家庭全部公共记忆
curl --unix-socket /run/agent-session/master.sock "${HEADERS[@]}" \
  -X DELETE "http://localhost/v1/memory/public?all=true"
```
- **返回示例**（`200 OK`）：
  - 单条：`{"memory_id": "shm_a1b2c3d4", "deleted": true, "already_deleted": false, "deleted_at_ms": 1797500100000, "revision": 2}`
  - 清空：`{"deleted": true, "cleared": true, "scope_type": "user"}`

#### 16) `POST /v1/memory/private/recall`
- **主要调用方**：`uclaw`、`ha_agent`、`master-agent`（召回本 Agent 跨线程沉淀的统一私有记忆，含自动提取与显式写入）。
- **权限与限流**：全部已鉴权 Agent（仅查本 Agent）；仅 `verified`；`snake_case`；请求体上限 `96 KiB`。
- **作用**：召回当前 Agent 跨线程维护的私有长期记忆（最多返回 5 条，自动过滤已过期的 `validity_date` 记忆）；支持 `timeout_ms` 超时控制、直绕大模型（`<= 0`）与 BM25F+热度降级。
- **请求参数**：`thread_id`（必填）、`query`（必填，`<= 4096` 字节）、`agent_id`（可选）、`lang`（可选）、`timeout_ms`（可选，默认 `4000` ms，`<= 0` 直绕降级）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/memory/private/recall \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "我平时喜欢喝什么咖啡豆？",
    "timeout_ms": 4000
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "memories": [
    {
      "usage": {"access_count": 3, "last_recalled_at_ms": 1796380500123, "recall_count": 2},
      "id": "mem_9f2a1c4d",
      "text": "用户喜欢浅烘耶加雪菲手冲咖啡豆，冲泡水温偏好92度。",
      "kind": "memory",
      "created_at_ms": 1796200000000,
      "create_time": "2026/12/02",
      "validity_date": "",
      "updated_at_ms": 1796200000000,
      "last_accessed_at_ms": 1796380500123,
      "source_thread_id": "thread-20261202-01",
      "source_turn_id": "uclaw-turn-003",
      "user_asserted": true,
      "evidence": "我平时最喜欢喝浅烘耶加雪菲手冲咖啡豆",
      "recall_triggers": ["咖啡", "咖啡豆", "耶加雪菲", "手冲"]
    }
  ],
  "revision": 7,
  "degraded": false,
  "reason": null,
  "access_recorded": true,
  "retrieval_method": "model",
  "model_candidate_count": 12,
  "model_candidate_content_bytes": 540,
  "elapsed_ms": 285
}
```
> 若查询被轻量策略判定无需召回，返回 `{"memories":[],"retrieval_required":false,"degraded":false,"elapsed_ms":0}`。详细机制见 [4.3 私有记忆召回](#43-私有记忆召回超时控制与降级方案)。

#### 17) `GET /v1/memory/private`（统一私有记忆列表、精确查询与状态查看）
- **主要调用方**：`uclaw`（含 `kruntime` `MEMORY.md` 虚拟磁盘映射与显式归档规则）、`ha_agent`、`master-agent`。
- **权限与限流**：全部已鉴权 Agent（强制锁定本 Agent）；仅 `verified`；`snake_case`。
- **作用**：直接查询统一 `private_memories` 表（**同时包含 LLM 自动提取记忆与各 Agent 显式写入记忆**），返回分区 `revision`、`memories`、`content_bytes`、`has_more` 及容量 `limits`（不刷新热度 `last_accessed_at_ms`）。
- **Query 参数**：`home_id`、`agent_id`、`id`、`namespace`（仅传 `memory_key` 时默认 `"default"`）、`memory_key`、`include_expired`（默认 `false`）、`limit`（默认 `100`，`1..=200`）、`offset`（默认 `0`，`0..=200`）。
- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  "http://localhost/v1/memory/private?namespace=memory_md&limit=50"
```
- **返回示例**（`200 OK`）：
```json
{
  "revision": 4,
  "memories": [
    {
      "id": "pm_9c87451a9ed9a403",
      "text": "# 用户工作区长期笔记\n- 偏好使用 pnpm\n- 所有电子发票按开票月份归档到 /NAS/财务/发票/YYYY-MM",
      "namespace": "memory_md",
      "memory_key": "MEMORY.md",
      "recall_triggers": ["工作区笔记", "报销归档"],
      "validity_date": "",
      "create_time": "2026/12/21",
      "created_at_ms": 1797500000000,
      "updated_at_ms": 1797500050000,
      "last_accessed_at_ms": 1797500050000,
      "row_revision": 2,
      "source_thread_id": "",
      "source_turn_id": "",
      "user_asserted": true,
      "usage": {"access_count": 1, "recall_count": 0, "last_confirmed_at_ms": 1797500050000, "retention_protected": false}
    }
  ],
  "content_bytes": 96,
  "has_more": false,
  "limits": {
    "memory_items": 200,
    "new_memory_text_bytes": 512,
    "explicit_text_bytes": 16384
  }
}
```

#### 18) `PUT /v1/memory/private`（新增或 CAS 更新纯文本私有记忆）
- **主要调用方**：`uclaw`（显式归档规则与 `kruntime` `MEMORY.md` 虚拟磁盘桥接）、`ha_agent`、`master-agent`。
- **权限与限流**：全部已鉴权 Agent（锁本 Agent）；仅 `verified` 且非语音只读会话（携带 `x-session-source: voice` 或 `source_thread_id` 指向 `voice`/`audio` 线程返回 `403 forbidden`）；`snake_case`；请求体上限 `2 MiB`；`text` 须为**纯文本字符串（严禁 JSON 对象，传入非字符串返回 `422`）**且 `<= 16 KiB`（单分区私有记忆默认统一上限 `200` 条，显式 `.md` KV 记忆与对话提取记忆完全一视同仁，统一按 `Tier 0..4` 5 级保留优先级过滤过期与久远未用条目并共享同一套召回链路）。
- **作用**：统一完成新增与 CAS 更新：
  - 省略 `id` 与 `memory_key` 时直接新建一条记忆并自动分配 `pm_<uuid>`；
  - 传入 `id` 或 `(namespace, memory_key)` 时执行 Upsert（支持可选 `expected_revision`：`0` 要求必须新建，正整数要求精确匹配当前 `row_revision`，冲突返回 `409 revision_conflict`）；
  - 所有写入均与模型自动提取记忆同等参与 `POST /v1/memory/private/recall`、`extract_private` 与 `autoDream`。
- **调用示例**：
```bash
# 新增显式纯文本归档规则（自动分配 pm_<uuid>）
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X PUT http://localhost/v1/memory/private \
  -d '{
    "text": "所有财务电子发票按开票月份归档到 /NAS/财务/发票/YYYY-MM 目录。",
    "recall_triggers": ["报销", "财务归档", "发票目录"],
    "validity_date": "2099-12-31"
  }'

# UClaw 虚拟 MEMORY.md 按 (namespace, memory_key) CAS 写入/更新
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X PUT http://localhost/v1/memory/private \
  -d '{
    "namespace": "memory_md",
    "memory_key": "MEMORY.md",
    "text": "# 用户工作区长期笔记\n- 偏好使用 pnpm\n- 备份盘挂载在 /volume3/backup",
    "recall_triggers": ["工作区笔记", "备份盘"],
    "expected_revision": 1
  }'
```

#### 19) `DELETE /v1/memory/private`（按 ID / 命名键删除或全量清空）
- **主要调用方**：`uclaw`、`ha_agent`、`master-agent`。
- **权限与限流**：全部已鉴权 Agent（锁本 Agent）；仅 `verified`；`snake_case`；参数放 Query：
  - **按 ID 删除**：`?id=<memory_id>`（可选 `expected_revision`）；
  - **按命名键删除（虚拟 `.md`）**：`?namespace=<ns>&memory_key=<key>`（可选 `expected_revision`；省略 `namespace` 默认 `"default"`）；
  - **全量清空**：`?all=true`，清空本 Agent 全部私有记忆并推进屏障阻止旧对话重提。
- **调用示例**：
```bash
# 按 ID 删除
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X DELETE "http://localhost/v1/memory/private?id=pm_9c87451a9ed9a403&expected_revision=2"

# 按 (namespace, memory_key) 删除虚拟文件
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X DELETE "http://localhost/v1/memory/private?namespace=memory_md&memory_key=MEMORY.md&expected_revision=2"

# 清空本 Agent 全部私有记忆
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X DELETE "http://localhost/v1/memory/private?all=true"
```
- **返回示例**（`200 OK`）：单条返回 `{"id": "...", "deleted": true}`（按命名键同时返回 `namespace`/`memory_key`）；清空返回 `{"deleted": true, "cleared": true}`。

---

### 3.6 一体化低延迟融合视图召回接口（1 个，各业务 Agent 直接调用）

#### 20) `POST /v1/recall/fused`
- **主要调用方**：`master-agent`、`ha_agent`、`uclaw`（对端到端首字延迟敏感的实时语音/工具编排场景，期望单次 HTTP 请求毫秒级取齐 4 类上下文与记忆）。
- **权限与限流**：全部已鉴权 Agent Socket（严格按本 Socket 绑定的 `agent_id` 隔离私有对话与私有记忆，公共记忆只读）；**仅 `verified`**（`unverified_voice` 与 `device_public` 统一返回 `403 forbidden`）；`snake_case`；请求体上限 `96 KiB`；**全程保证零大模型调用**（内部强制对私有记忆与私有上下文传 `timeout_ms = 0` 直绕无模型降级路径，且公共记忆与最近轮次均为纯 SQLite 确定性读取，单次预取近轮后并发通过 `tokio::join!` 执行并支持局部优雅降级，均耗 `< 5ms`）。
- **请求参数**：

| 字段 | 类型 | 必填 | 默认值 | 约束与说明 |
| :--- | :--- | :---: | :---: | :--- |
| `thread_id` | `string` | 是 | - | 当前会话线程 ID |
| `agent_id` | `string` | 否 | Socket 绑定值 | 若传，须与当前 Socket 绑定值完全一致，否则 `403 forbidden` |
| `query` | `string` | 是 | - | 当前用户查询文本，非空且 `<= 4096` 字节 |
| `lang` | `string` | 否 | 自动探测 → `en` | 可选 6 语及 BCP-47 语言码（`zh-Hans`/`en`/`de`/`it`/`fr`/`es`） |
| `recent_turn_count` | `integer` | 否 | `4` | 返回的最近私有对话轮次数，范围 `1..=20` |
| `max_turns` | `integer` | 否 | `5` | `private_context` 最多返回的历史轮次数，范围 `1..=100` |
| `max_bytes` | `integer` | 否 | `4096` | `private_context` 返回正文总字节预算，范围 `1..=65536` |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/uclaw.sock "${HEADERS[@]}" \
  -X POST http://localhost/v1/recall/fused \
  -d '{
    "thread_id": "thread-20261204-01",
    "query": "宝宝房那个保修期和夜间睡眠设定是多少？",
    "lang": "zh-Hans",
    "recent_turn_count": 4,
    "max_turns": 5,
    "max_bytes": 4096
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "lang": "zh-Hans",
  "model_free": true,
  "model_invocations": 0,
  "dedup_dropped_count": 1,
  "recent_turns": [
    {"turn_id": "t_recent_lead", "completed_at_ms": 1797903000000, "messages": ["..."]}
  ],
  "public_memory": {
    "memories": {
      "device_aliases": [{"id": "c0", "alias": "宝宝房", "map": "儿童房"}],
      "clarification_defaults": [],
      "media_preferences": {"music_like": [], "music_dislike": [], "video_like": [], "video_dislike": []},
      "volume_preference": [],
      "locale_preference": [],
      "reply_preferences": [{"id": "c0", "text": "回复尽量简洁"}]
    },
    "media_matched": false,
    "elapsed_ms": 1
  },
  "private_memory": {
    "memories": [{"id": "pm_daikin_sleep", "text": "大金中央空调夜间睡眠模式设定26度低风静音。"}],
    "degraded": true,
    "reason": "model_bypassed",
    "retrieval_method": "bm25_decay_fallback",
    "fallback_branch": "current_context_intersect",
    "elapsed_ms": 2
  },
  "private_context": {
    "turns": [{"turn_id": "t_hist_daikin", "messages": ["..."]}],
    "messages": ["..."],
    "turn_count": 1,
    "content_bytes": 118,
    "degraded": true,
    "reason": "model_bypassed",
    "retrieval_method": "fts5_bm25_fallback",
    "fallback_branch": "current_context_intersect",
    "elapsed_ms": 2
  },
  "degraded": false,
  "elapsed_ms": 3
}
```
> **融合视图行为说明**：
> - `recent_turns` 先单次预取（内部取 `recent_turn_count.max(3)` 保全 3 轮上文切片），再由 `tokio::join!` 并发执行 `public_memory`、`private_memory`、`private_context` 三个子通道；若局部通道发生存储或超时异常，接口返回 HTTP `200`、置顶层 `degraded: true` 并在 `partial_errors` 中标明失败通道，其余健康通道数据仍正常返回；
> - `filter_recent_turns_preserving_relevance` 在 BM25F 相关性降序截断与按时间正序排序**之前**自动剔除 `private_context` 中已在 `recent_turns` 出现的引导轮次自回声（剔除条数记于 `dedup_dropped_count`），防止高相关历史轮次被挤出；
> - 当用户发纯寒暄或纯设备控制指令（如“帮我开灯”）时，`public_memory` 仍正常返回家居别名/澄清/音量等 Grounding 记忆，而 `private_memory` 与 `private_context` 由前置策略跳过返回 `retrieval_required: false`（前置过滤非对称设计）；
> - 本接口定位为**零模型超低延迟确定性视图**，适合对时延敏感的主链路；若需要 LLM 语义拒答（例如未见新品牌词与库存旧品牌的词汇碰撞负例）或零词面重合的二层联想，请调用常规带模型的 `POST /v1/memory/private/recall` 与 `POST /v1/context/private/search`。

---

### 3.7 管理员合规擦除接口（1 个，Admin Socket 专用）

以下接口**仅暴露在配置了 `admin = true` 的 `admin.sock` 上**，任何普通 Agent Socket 访问 `/v1/admin/*` 均统一返回 `403 forbidden`。

#### 21) `POST /v1/admin/subjects/{owner_id}:purge`
- **主要调用方**：运维管理端 / 账号注销与设备解绑合规治理系统。
- **权限与限流**：仅 `admin.sock`；无需业务主体头；请求体上限 `96 KiB`（可空，同时兼容 `camelCase` 与 `snake_case` 字段名）。
- **作用**：单事务物理擦除指定主体 `owner_id`（`usr:<64位小写hex>` 或 `dev:{home_id}:{sn}`）的全部线程、消息、私有轨迹、摘要、长期记忆、`owner_state` 并同步清空进程内 `TouchBuffer` 缓存。**严禁**传入 `__home__`（返回 `400`）。
- **请求参数（可选 JSON Body）**：

| 字段（同时兼容 `snake_case`） | 类型 | 必填 | 默认值 | 说明 |
| :--- | :--- | :---: | :---: | :--- |
| `rawOpenid` / `raw_openid` | `string` | 否 | - | 可选防误删二次核验：传入原始 OpenID 时，服务端校验 `usr:sha256(rawOpenid) == owner_id`，不匹配返回 `400 raw_openid_mismatch` |
| `homeId` / `home_id` | `string` | 否 | 全部家庭 | 省略时清除该主体跨所有家庭的数据；传入时仅清除指定家庭下的数据（`dev:{home}:{sn}` 若与 `homeId` 不一致返回 `400`） |
| `includeHome` / `include_home` | `boolean` | 否 | `false` | 设为 `true` 且同时指定 `homeId` 时，将该家庭下 `__home__` 家庭级共享记忆立即标为墓碑删除（所有读接口即时返回 0 条活跃记忆，同时保留 7 天墓碑供同家庭其他终端增量清理缓存）并撤销未完成的家庭记忆任务 |

- **调用示例**：
```bash
curl --unix-socket /run/agent-session/admin.sock \
  -H "Content-Type: application/json" \
  -X POST "http://localhost/v1/admin/subjects/usr:3f1a...e89c:purge" \
  -d '{
    "rawOpenid": "openid-alice-001",
    "homeId": "home-1001",
    "includeHome": false
  }'
```
- **返回示例**（`200 OK`）：
```json
{
  "status": "purged",
  "ownerId": "usr:3f1a...e89c"
}
```

---

## 4. 核心召回接口专项使用指南

### 4.1 公共记忆召回：6 类认知记忆结构与客户端接入指南

`POST /v1/memory/public/recall` 返回的 `memories` 对象固定包含以下 **6 类**结构化公共记忆（由全部 `verified` Agent 经 `POST /v1/messages` 统一“公共优先”自动维护，或由 `master-agent` 通过显式 `/v1/memory/public` CRUD 维护，同家庭下按 `home` / `user` 双作用域隔离共享；`unverified_voice` / `device_public` 仅下发 `home` 两类，其余 4 类置空且 `media_matched: false`）：

| 类别名 | 归属作用域 | 数据结构 | 召回触发/过滤规则 | 冲突归并策略 | 主要消费方 |
| :--- | :---: | :--- | :--- | :--- | :--- |
| `device_aliases` | `home` | `[{"id", "alias", "map", "create_time"}]` | 仅返回 `alias` 或 `map` 命中当前 `query` 的条目 | 同 `alias` 取 `create_time` 最新者 | `ha_agent`（Grounding） |
| `clarification_defaults` | `home` | `[{"id", "command", "clarify", "create_time"}]` | 仅返回 `command` 与当前 `query` 匹配的条目 | 同 `command` 取 `create_time` 最新者 | `ha_agent`（Grounding） |
| `media_preferences` | `user` | `{"music_like":[], "music_dislike":[], "video_like":[], "video_dislike":[]}` | 仅当 `query` 命中多语言媒体/音量词表（`media_matched == true`）时返回，否则返回空数组 | 4 个数组各自去重合并；若 `like` 与 `dislike` 存在同项冲突，按 `create_time` 保留最新极性并移除冲突旧项 | `ha_agent`（Grounding） |
| `volume_preference` | `user` | `[{"id", "defaultVolumeCap": "0"~"100", "create_time"}]` | 仅当 `media_matched == true` 时返回，否则返回 `[]` | 取 `create_time` 最新单条 | `ha_agent`（Grounding） |
| `locale_preference` | `user` | `[{"id", "locale": "zh-Hans"\|"en"\|"de"\|"it"\|"fr"\|"es", "create_time"}]` | 始终下发 | 取 `create_time` 最新单条 | `ha_agent` & `master-agent` |
| `reply_preferences` | `user` | `[{"id", "text", "create_time"}]` | 始终下发 | 按 `text` 去重保留全部有效偏好 | `master-agent` |

#### A. `ha_agent` 在 Grounding 阶段的 5 类公共记忆具体接入方案

`ha_agent` 收到 `master-agent` 下发的子任务后，建议先调用 `POST /v1/memory/public/recall`，将返回的 5 类家庭控制记忆直接嵌入 **Entity Grounding（实体对齐）→ Intent Slot Filling（槽位补全）→ Action Guardrail（执行护栏）→ Response Localization（回复语种）** 流水线：

1. **`device_aliases`（设备/房间别名映射）——实体解析前置归一化**
   - **数据结构**：`{"alias": "宝宝房", "map": "次卧"}`（服务端写入阶段已结合 V2 双向语义提示词与 Rust 两层方向兜底自动区分“宝宝房就是儿童房”与“把次卧叫做宝宝房”，确保 `alias` 始终为用户口语简称、`map` 为目标标准设备/房间名）。
   - **接入方式**：在向 Home Assistant 设备表做实体匹配之前，先将 `device_aliases` 注入 Grounding 词典或执行前替换/同义词扩展。例如用户说“把宝宝房灯关掉”，命中 `宝宝房 -> 次卧` 后，Grounding 直接检索 `次卧` 区域的 `light.*` 实体，避免匹配失败或误控其他房间。
2. **`clarification_defaults`（澄清默认规则）——模糊指令免反问直达**
   - **数据结构**：`{"command": "开灯", "clarify": "打开客厅主灯"}`。
   - **接入方式**：当槽位解析发现存在多个候选设备或缺少必选参数时，优先检查 `clarification_defaults`：若存在匹配条目，直接采纳 `clarify` 作为默认意图/目标参数完成 Grounding 并执行；若用户当前指令已显式指定具体目标（如“开书房台灯”），则以当前显式指令优先。
3. **`media_preferences`（媒体偏好）——内容检索加权与黑名单过滤**
   - **数据结构**：`{"music_like": ["民谣"], "music_dislike": ["重金属"], "video_like": ["科幻片"], "video_dislike": ["恐怖片"]}`。
   - **接入方式**：检查响应中的 `media_matched == true` 后生效：泛指播放/推荐请求时将 `music_like` / `video_like` 作为加权条件，选曲/选片前用 `music_dislike` / `video_dislike` 做强过滤；用户显式点播具体歌手/片名时以本次点播为准。
4. **`volume_preference`（音量偏好上限）——动作执行安全护栏**
   - **数据结构**：`{"defaultVolumeCap": "40"}`（字符串形式的 `0..=100` 整数）。
   - **接入方式**：当 `media_matched == true` 且存在 `volume_preference[0].defaultVolumeCap` 时，播放媒体未指定音量或“调大一点声音”时将目标音量钳制在 `<= int(defaultVolumeCap)`；仅当用户显式说出具体数值突破上限时按本次显式数值执行。
5. **`locale_preference`（语言偏好）——话术与多语种实体对齐**
   - **数据结构**：`{"locale": "zh-Hans"}`（支持 `"zh-Hans"` / `"en"` / `"de"` / `"it"` / `"fr"` / `"es"`）。
   - **接入方式**：若返回非空，将 `locale` 设为 `ha_agent` 生成执行回执、澄清反问、错误提示以及 TTS 播报的目标语种。

#### B. `master-agent` 对 `reply_preferences`（与 `locale_preference`）的接入方案

- **`reply_preferences`（回复偏好）**：
  - **数据结构**：`[{"text": "回复尽量简短直接"}, {"text": "不要使用表情符号"}]`。
  - **接入方式**：在 `master-agent` 汇总 `ha_agent` / `uclaw` 结果并生成面向用户的最终回复时，将 `reply_preferences[*].text` 拼接注入 System Prompt 的“用户回复风格约束”段落，同时结合 `locale_preference` 锁定输出语种。

---

### 4.2 公共上下文召回：4 KB 滚动摘要 + 最近对话轮次

`POST /v1/context/public` 是多 Agent 协同的共享对话上下文入口：

1. **只读共享，写者唯一**：仅 `master-agent`（`public_writer = true`）写入的 `user` 和 `assistant` 消息会进入公共对话流；`ha_agent`、`uclaw` 与 `master-agent` 均可通过同一 `thread_id` 读取到完全一致的公共上下文。
2. **可配置滚动摘要（`[maintenance].summary_enabled` 与 `summary_max_bytes`）**：
   - 通过 `[maintenance].summary_enabled` 控制全局开关（默认 `true`）：设为 `false` 时完全跳过摘要入队、认领、Worker 启动与执行（0 摘要任务、0 模型调用），不影响记忆提取与召回；
   - 开启时后台每完成一轮 `master-agent` 对话，会异步执行 `note_refine` 提炼该轮核心事实并追加到 `summary.text`；
   - 压缩触发阈值由 `[maintenance].summary_max_bytes` 动态配置（默认 `4096`，支持 `1024..=65536`）：响应字段 `summary_compression_threshold_bytes` 返回当前配置值，`summary_max_bytes` 返回对应物理存储上限（`threshold + 320 + 1`，默认 `4417` 字节），达到阈值后下一次维护先执行 `note_compress` 压缩精简再追加新轮次；
   - `summary_pending: true` 表示 `recent_turns` 中存在 `seq > summary.through_seq` 的最新对话尚未完成后台精炼，但这些最新对话已完整包含在 `recent_turns` 中，客户端直接一并使用即可，无需等待。
3. **客户端推荐拼装方式**：将 `summary.text` 作为“历史会话背景摘要”，紧接 `recent_turns` 作为“近期对话上下文”送入 Prompt，既控制 Token 预算又保留近期指代连贯性。

---

### 4.3 私有记忆召回：超时控制与降级方案

`POST /v1/memory/private/recall` 用于为私有 Agent（如 `uclaw`、`ha_agent`）召回跨 `thread_id` 的个人长期事实/偏好（按 `(owner_id, home_id, agent_id)` 严格隔离，无分区条数硬上限，自动过滤已过期的 `validity_date` 记忆；写入阶段 `validity_date` 兼容 6 语相对/绝对日期及单日日内时段/时刻/日内范围，并统一规整为 `YYYY/MM/DD`）。

#### 1) `timeout_ms` 超时参数规则

| 调用方传入 `timeout_ms` | 实际行为 | `retrieval_method` | `degraded` / `reason` |
| :--- | :--- | :--- | :--- |
| `1` ~ `180000`（合法正整数） | 以该毫秒数限制大模型 `select_memory` 最大耗时 | 成功：`"model"`<br>超时：`"bm25_decay_fallback"` | 成功：`false` / `null`<br>超时：`true` / `"deadline_exceeded"` |
| `0` 或负整数（如 `-1`） | **直接跳过大模型**（仍轻量加载最近 2 轮私有对话用于隐式指代上下文兜底），立即执行降级召回 | `"bm25_decay_fallback"` | `true` / `"model_bypassed"` |
| 省略或非法值（`null`、小数、字符串、布尔、`> 180000`） | **自动回退默认值 `4000` ms（4s）**（对应配置 `[recall].private_memory_timeout_ms`，范围 `50..=180000`） | 同上 | 同上 |

#### 2) 正常路径与超时降级方案

- **正常路径（`retrieval_method: "model"`）**：
  1. 先读取当前 `thread_id` 最近 3 轮私有对话，再从全部未过期私有记忆执行 **三路粗召** 合并去重：当前 `query` 6 语 fielded BM25F Top **12** + 最近 1–2 轮用户上下文 BM25F Top **4** + 平滑半衰期热度分（45 天半衰期、`BASELINE = 0.10`、`CAP = 2.0`）独立封顶 Top **3**；
  2. 将候选集与最近 3 轮私有对话送入本地大模型 `select_memory`（严格受 `timeout_ms` 控制），精准挑选最多 **5 条**；
  3. 命中后通过进程内异步批量缓冲区（`TouchBuffer`）延迟刷盘 `usage`，避免前台召回争抢 SQLite 写锁。
- **降级方案（`retrieval_method: "bm25_decay_fallback"`）与本地 LLM 熔断器**：
  - 触发条件：`timeout_ms <= 0`（`model_bypassed`）、大模型超时（`deadline_exceeded`）、**熔断器打开（`model_circuit_open`）**、模型不可用或输出非法（`model_unavailable` / `invalid_model_output`），或召回期间记忆被并发修改（`memory_changed_during_recall`）；
  - **LLM 熔断器**：连续 **3 次**模型超时/不可用自动触发熔断（初始冷却 **20s**，探测失败指数退避），熔断期间 **10ms 内直走降级**；
  - **降级算法（`< 5ms`，零前置正则拦截）**：无 `skip_recall` 前置过滤，调用即执行检索；采用固定尺度有界乘法弱增益 $H_i = B_{\text{eff}}(i) \cdot (1 + 0.12 \cdot U_i)$、6 语过去/今天/未来相对日期窗口匹配（剥离日期残词）、多槽位自适应截断（`3 → 6/10/12` 条）、二跳实体桥接与 6 语开放式推荐/饮食安全画像补充（含 `.md` KV 平权）；所有返回条目递增 `recall_count`，满足五重锚点门禁与 6 小时冷却的核心主字段命中同步记录有效访问强化。

---

### 4.4 私有上下文召回：超时/轮次/字节控制与降级方案

`POST /v1/context/private/search` 用于在单个 `thread_id` 的私有对话历史中按语义/日期/关键词回溯历史执行记录（含 `user`、`tool`、`assistant` 完整轮次），按 `(owner_id, home_id, thread_id, agent_id)` 严格隔离。

#### 1) 三大核心参数说明

| 参数 | 默认值 | 有效范围 | 作用与截断表现 |
| :--- | :---: | :---: | :--- |
| `timeout_ms` | `3000`（3s） | 正整数 `1..=180000`；`<= 0` 直绕降级；非法值默认 `3000` | 限制 `search_plan` 大模型规划最大耗时；超时或 `<= 0` 自动切换 FTS5+BM25 降级 |
| `max_turns` | `10` | `1..=100` | 限制最多返回的完整 `turn_id` 轮次数；超出时 `truncated: true`、`limit_reason: "max_turns"` |
| `max_bytes` | `4096`（4 KB） | `1..=1048576`（1 MiB） | 限制返回轮次总消息字节数（整轮为单位不截半轮）；超出时 `truncated: true`、`limit_reason: "max_bytes"` |

#### 2) 正常路径与超时降级方案

- **正常路径（`retrieval_method: "model"`）**：零 `skip_context_recall` 前置拦截，调用即直接通过大模型 `search_plan` 提取 `date_term` 与 `keywords`，严格解析 6 语日期泛词与具体单日的日内时段/具体时刻/日内范围（如 `"昨天下午"`、`"上周三上午九点半"`、`"11月5号上午9点到11点半"` 等），结合 SQLite FTS5 与窄窗口/0 命中补召回返回完整轮次。
- **全错误自动降级与直绕方案（`retrieval_method: "fts5_bm25_fallback"`）**：模型超时、熔断、不可用、输出异常或 `timeout_ms <= 0` 时，自动执行 5 步确定性降级：6 语日期泛词提取与单日时段/时刻吸收（含包含去重与防误伤守卫）→ 原始 Query 剥离日期与虚词清理并按语言词干分词 → 多轮隐式指代实体补全（最近 2 轮提取至多 4 个实体词，防话题切换泄露）→ SQLite FTS5 + BM25 检索与跨实体过滤 → 按相关性挑选并严格满足 `max_turns` / `max_bytes` 预算。

---

## 5. 典型业务链路与标准调用时序指南

### 5.1 场景 A：Uliya App 基础会话读写与设置页记忆管理

所有来自 Uliya App 的会话操作均经由 `master-agent` 校验身份与安全档位后，通过 `master.sock` 代理转发：

1. **打开 App / 侧边栏加载**：调用 `GET /v1/threads?limit=20` 拉取当前档位线程列表；新建或重命名会话时调用 `PUT /v1/threads`；删除会话时调用 `DELETE /v1/threads/{thread_id}`。
2. **进入某个会话页**：调用 `GET /v1/threads/{thread_id}/messages?limit=50&order=asc` 拉取历史消息；用户向上滑动看更早记录时传 `beforeMessageId=<顶部消息ID>&order=asc`。
3. **发送与接收消息**：`master-agent` 统一通过 `POST /v1/messages` 的 `messages` 数组写入对话（推荐在回复生成后通过 `messages: [user, assistant]` 单事务整轮原子落盘；流式分步落盘时亦分别传单元素 `messages: [{...}]` 数组）（`verified` 档位下同步落库公开线程表与认知表，并按 `manage_memory` 决定是否触发 4 KB 摘要与 6 类公共记忆提取；非 `verified` 档位仅写入对应档位的公开线程表）。
4. **设置页管理 6 类公共记忆**：调用 `GET /v1/memory/public` 拉取全量 6 类公共偏好与墓碑，编辑/新增调用 `PUT /v1/memory/public`，删除调用 `DELETE /v1/memory/public?memory_id=...`（清空调用 `?all=true`）。

---

### 5.2 场景 B：多 Agent 协同对话与认知记忆维护链路

一次完整的用户请求由 **`master-agent` 总控编排**、**`ha_agent`（家居控制执行）** 与 **`uclaw`（综合任务/工具执行）** 协同完成，各自通过独立 UDS Socket 接入：

```mermaid
sequenceDiagram
    autonumber
    actor User as 用户 / Uliya App
    participant Master as master-agent (master.sock)
    participant Session as agent-session-service (SQLite + 异步维护)
    participant HA as ha_agent (ha_agent.sock)
    participant UClaw as uclaw (uclaw.sock)

    User->>Master: 发送原始 Query（指定或新建 threadId）

    rect rgb(235, 245, 255)
        Note over Master,Session: 阶段 1：公开用户消息落盘与公开上下文/记忆召回
        Master->>Session: POST /v1/messages (role="user", 原始 Query)
        Session-->>Master: 200 {count: 1, message_seq, completed: false, results}（verified 下自动同步公共线程并入队公共记忆提取）
        par 拉取公开上下文与认知偏好
            Master->>Session: POST /v1/context/public (thread_id)
            Session-->>Master: 200 {summary(4KB滚动摘要), recent_turns(最近2轮)}
        and
            Master->>Session: POST /v1/memory/public/recall (thread_id, query)
            Session-->>Master: 200 {6类公共记忆: reply_preferences / locale_preference 等}
        end
        Note over Master: 任务编排：拆分子任务分发给 ha_agent / uclaw
    end

    par 阶段 2A：ha_agent 家居控制执行链路
        Master->>HA: 下发家居控制子任务 Query
        HA->>Session: POST /v1/messages (role="user", 子任务 Query)
        Session-->>HA: 200 {completed: false}
        HA->>Session: POST /v1/memory/public/recall (thread_id, 子任务 Query)
        Session-->>HA: 200 {device_aliases, clarification_defaults, media_preferences, volume_preference, locale_preference}
        opt 读写槽位草稿或临时免线程语音轨迹
            HA->>Session: GET/POST /v1/private-entries (threadId 或 ephemeralSessionId)
            Session-->>HA: 200 {entries / entry}
        end
        loop 工具调用过程（0..N 次）
            HA->>Session: POST /v1/messages (role="tool", 工具调用与执行结果)
            Session-->>HA: 200 {completed: false}
        end
        HA->>Session: POST /v1/messages (role="assistant", 子任务完成结果)
        Session-->>HA: 200 {completed: true}
        HA-->>Master: 交付家居控制执行结果
    and 阶段 2B：uclaw 综合任务执行链路
        Master->>UClaw: 下发综合任务子任务 Query
        UClaw->>Session: POST /v1/messages (role="user", 子任务 Query)
        Session-->>UClaw: 200 {completed: false}
        par 公共上下文 + 语义私有记忆/历史检索 + 虚拟.md读取
            UClaw->>Session: POST /v1/context/public (thread_id)
            Session-->>UClaw: 200 {summary, recent_turns}
        and
            UClaw->>Session: GET /v1/memory/private?namespace=memory_md
            Session-->>UClaw: 200 {memories(虚拟.md), revision}
        and
            UClaw->>Session: POST /v1/memory/private/recall (query, timeout_ms=4000)
            Session-->>UClaw: 200 {memories(Top5), degraded?, retrieval_method}
        and
            UClaw->>Session: POST /v1/context/private/search (query, max_turns, max_bytes, timeout_ms)
            Session-->>UClaw: 200 {turns, messages, truncated?, retrieval_method}
        end
        loop 多步工具执行与轨迹记录（0..N 次）
            UClaw->>Session: POST /v1/messages (role="tool") / POST /v1/private-entries
            Session-->>UClaw: 200 OK
        end
        UClaw->>Session: POST /v1/messages (role="assistant", 子任务最终结果)
        Session-->>UClaw: 200 {completed: true}
        UClaw-->>Master: 交付综合任务执行结果
    end

    rect rgb(240, 250, 240)
        Note over Master,Session: 阶段 3：总控汇总答复与公开轮次闭环
        Note over Master: 结合 reply_preferences + locale_preference 汇总生成最终回复
        Master-->>User: 返回最终答复
        Master->>Session: POST /v1/messages (role="assistant", 最终答复)
        Session-->>Master: 200 {count: 1, message_seq, completed: true, results}（verified 下自动同步公共线程并触发 4 KB 摘要精炼）
    end
```

---

### 5.3 场景 C：UClaw 虚拟 `.md` 磁盘桥接、纯存储模式与统一双表读写

- **UClaw `kruntime` `MEMORY.md` 虚拟磁盘桥接（直连统一 `private_memories` 表）**：
  - 若 UClaw 选择自行管理记忆、仅将 `agent-session-service` 用作对话与记忆存储底座，在 `POST /v1/messages` 时传入 `manage_memory: false`（跳过自动记忆提取、摘要与 `autoDream`）；若希望与服务自动记忆管理联动，则保持默认 `manage_memory: true`。
  - 启动或进入任务时，调用 `GET /v1/memory/private?namespace=memory_md` 挂载虚拟 `.md` 记忆文件；
  - `kruntime` 写入或覆盖 `.md` 笔记时调用 `PUT /v1/memory/private`（传入 `namespace`、`memory_key`、纯文本 `text` 与 `expected_revision` 防止并发覆盖），写入显式归档规则时调用 `PUT /v1/memory/private`（省略 `id`/`memory_key` 自动生成 `pm_<uuid>`，纯文本非 JSON），删除文件时调用 `DELETE /v1/memory/private?namespace=memory_md&memory_key=MEMORY.md`。所有写入均与模型自动提取的私有记忆同等参与 `/v1/memory/private/recall`、`extract_private` 与 `autoDream`。
- **公共记忆读写分工与增量同步**：
  - 显式 CRUD（`PUT/DELETE /v1/memory/public`）仅限 `master-agent`（`public_writer = true`）+ `verified`；`POST /v1/messages`（`verified` + `manage_memory: true`）全 Agent 统一走「公共优先 → 私有回退」自动维护；
  - 各 Agent 本地缓存公共记忆时，携带 `GET /v1/memory/public?include_tombstones_since_ms=<上次游标>`（截断时用 `tombstone_cursor=<next_tombstone_cursor>` 续页），即可按 7 天墓碑精准剔除已删除项。

---

### 5.4 客户端接入最佳实践 Checklist

1. **统一透传 `threadId` / `thread_id`**：`master-agent`、`ha_agent`、`uclaw` 在同一次会话中共享同一线程 ID，确保公开上下文连贯而私有轨迹/私有记忆按 `agent_id` 严格隔离。
2. **注意 JSON 命名风格**：`/v1/threads*`、`/v1/private-entries` 使用 **`camelCase`**；`/v1/messages`、`/v1/context/*`、`/v1/memory/public*`、`/v1/memory/private*` 统一使用 **`snake_case`**，且全部开启 `deny_unknown_fields`。
3. **按需控制 `manage_memory`**：需要由服务自动维护记忆与摘要时保持默认 `true`；仅需存储与检索对话（如 UClaw 自主维护 `.md` 记忆）时显式传 `false`。
4. **正确选择三档安全头**：手机 App 登录态和声纹通过的语音传 `user + verified`；绑定设备但未过声纹的语音传 `user + device_bound_unverified`；无登录态公共设备传 `device_public + public_unverified + x-device-principal`，切勿混传 `x-openid` 与 `x-device-principal`。
5. **优先使用 `messages` 批量原子落盘完整轮次并稳定复用幂等键**：在轮次闭环时推荐通过 `POST /v1/messages` 的 `messages: [user, tool..., assistant]` 一次性单事务提交整轮消息，使后台 `extract_private` 稳定获取完整轮次上下文；网络重试时复用相同 `message_id` / `idempotencyKey`，服务端自动按条幂等返回 `duplicate: true`。
6. **合理设置 `timeout_ms` 与优雅降级**：实时语音场景私有召回可传 `timeout_ms: 1500~3000` 或 `0`（直走毫秒级降级）；遇到 `degraded: true` 或 `truncated: true` 时直接使用返回的降级/截断结果并记录观测字段。
7. **显式透传 `lang`**：已知语种时在写入与召回请求中显式透传 `lang`（`zh-Hans`/`en`/`de`/`it`/`fr`/`es`），提升多语言日期解析与词干检索精度。

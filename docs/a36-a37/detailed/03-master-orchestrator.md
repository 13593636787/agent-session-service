# 模块 3：HA Master Agent 路由与有界编排详细设计

> [!NOTE]
> **方案演进提示**：最新独立主控 `ug-master-agent` 详细设计、三路线对比与 HA100 真机压测见 [`master-agent/`](master-agent/README.md) 及原型 [`../poc/master-agent/`](../poc/master-agent/README.md)；本文保留原 v7.4 进程内方案供顶层文档兼容对照。

**对应总纲：** [Spec](../SPEC.md) R1–R6、P1–P5 · [Design](../DESIGN.md) §2 · **涉及团队：** HA（Rust 编排实现）、算法团队（`MasterRouter` 模型与评测）、产品团队（冲突与降级文案）。

## 1. 职责定位与核心不变量

`MasterOrchestrator` 位于 `homeagent-runtime` 顶层，统一承接用户每一轮输入，遵守五条硬性不变量：

1. **顶层幂等准入与路由冻结：** 在写公共会话和触发任何路由前，统一由 Master 执行 `TurnAdmissionRepository`（`turn_id + request_digest` 冲突检测与已完成回执重放），并在派发前持久化不可变的任务分配计划（`master_turn_plans`），杜绝重试或重启后因模型重路由改变目标或子任务编号。
2. **单域零损耗直通：** 单一 Sub-Agent 可处理的请求，不增加主模型二次改写或缓冲汇总；HA 单域保持确定性模板回复与毫秒级 NLU 快路径，UClaw 单域保持流式进度与首字延迟（TTFT）。
3. **有界非自治编排：** 复合编排限制 `depth = 1`（仅 `Master -> Sub-Agent`）、`max_steps <= 3`、`max_subtasks <= 4`，区分同步交互期限与后台长任务租约；不建立开放式自治循环。
4. **原话语义保真与外部输出零授权：** `MasterRouter` 只读取用户当轮原话、Uliya 表面元数据与有界公开历史摘要；子任务必须携带完整原始请求及否定/条件上下文并由执行方核验对应目标，不能把任意子串命中当作授权；**外部 Sub-Agent 的任何返回结果或未受理诊断（`partial_declined`）永远不能成为触发新增 HA 设备动作的依据**。
5. **回执诚实性：** 对外回复严格受各 Sub-Agent 返回的结构化终态约束，禁止将未执行、待确认或失败的步骤润色为“已完成”。

---

## 2. 顶层准入与三级入口分流流水线（Pre-Stage → Stage 0 → Stage 1 → Stage 2）

每一轮请求到达 `MasterOrchestrator` 后，按以下确定性顺序执行：

```text
TurnRequest 进入 MasterOrchestrator
 │
 ├─ [Pre-Stage] 顶层幂等准入与冻结计划恢复（Top-Level Turn Admission）
 │    ├─ 若携带内联 regenerateOf（且省略 message/text），先只读调用 prepare_message_regenerate 还原原 user_message 输入
 │    ├─ 计算全量规范化指纹 request_digest（含主体、security_tier、文本、AttachmentRef、attachmentAction、mentions/experts/skills/mode/think、regenerateOf、resume 载荷）
 │    ├─ TurnAdmissionRepository::admit(turn_id, request_digest)
 │    │    ├─ Conflict        ─► 立即返回冲突错误（零记账、零派发）
 │    │    ├─ Replay(receipt) ─► 直接重放已完成回执（零重跑）
 │    │    └─ Execute         ─► 若 master_turn_plans 已存在该 turn_id 的冻结计划（断流重试/进程恢复），
 │    │                           跳过路由直接按原冻结计划继续执行未完成步骤
 │    └─ 首次执行：若请求携带 thread_id（重生成模式除外），向 ConversationRecordRepository 幂等登记公共用户消息；
 │                  若未携带 thread_id（兼容 1130 无线程即时请求），跳过公共会话记账，按 scope_key = 'session:{session_id}' 管理运行状态
 │
 ├─ [Stage 0] 挂起子任务与新话题优先仲裁（按 (owner_id, scope_key, security_tier) 严格限定可见挂起项）
 │    ├─ 显式 resume / cancel（带 interrupt_id） ─► 冻结恢复绑定并直达目标 Sub-Agent resume / cancel
 │    └─ 无显式 ID，但当前会话存在 >= 1 个活动 awaiting_input 挂起项：
 │         ├─ 先判定输入性质：是否属于“明确新话题/新指令”（或携带新 AttachmentRef / UserMessageMention / @Expert）
 │         │    └─ 是明确新话题（无论当前有 1 个还是多个挂起项！） ─► 保留所有既有挂起项不变，直接进入 Stage 1
 │         └─ 属于“针对挂起问题的回答或取消”：
 │              ├─ 仅 1 个挂起项 ─► 直达该挂起项所属 Sub-Agent resume / cancel
 │              └─ >= 2 个挂起项 ─► 若回答唯一命中某一项的候选集（如“按开票月份”），定向恢复该项；
 │                                  若回答含糊可匹配多项（如裸说“确认 / 第二个 / 取消”），Master 追问确认哪一项（禁止猜测）
 │
 ├─ [Stage 1] 确定性单句守门 + Primary NLU 快路径（FastPathGuard + Primary NLU）
 │    ├─ A35 模式（无外部 Sub-Agent） ─► 100% 冻结 Single(ha) 计划并直入进程内 HaDomainSubAgent
 │    └─ A36/A37 模式：先过确定性 FastPathGuard（无 AttachmentRef/mentions/skills/experts、无多句连接词、无外部域锚点词、无否定/条件词）
 │         └─ 守门通过则调用一次 Primary NLU（~65–80ms）：
 │              └─ 若返回 SUPPORTED_TOOL（工具名命中 ToolBindingCatalog::supported_tool_names()）或 PERSONA_DATABASE / COND_TOOL_QUERY
 │                   ─► 冻结 Single(ha) 计划，携带本次 NLU 结果直入 HaDomainSubAgent（原 HA 路径零改动）
 │
 └─ [Stage 2] 默认 NluBoundaryMasterRouter（可按需插拔升级为 LlmMasterRouterClient）
      ├─ 单句未命中 HA 域（复用 Stage 1 NLU 结果，0 次重复调用），或带外部域锚点/附件/@专家 ─► 直接 Single(uclaw) 交由 UClaw 内部路由（注：未核验语音无外部锚点时保守留在 HA）
      ├─ 复合句 ─► 确定性分句 + 否定/条件护栏 + 逐句 Primary NLU（剥离前导连接词）判 HA/UClaw，同域全肯定自动折叠为 single
      ├─ 冻结路由计划写入 master_turn_plans 并输出 master.route 结构化日志后再开始派发：
      ├─ Single(ha)    ─► HaDomainSubAgent（若 Stage 1 已跑 NLU 则复用结果，不二次请求）
      ├─ Single(uclaw) ─► UClawSubAgent（Single Pass-Through 流式透传，默认交互窗口 45s 可配置）
      ├─ Composite     ─► 进入第 4 节有界编排状态机
      └─ Clarify       ─► Master 登记路由级挂起并返回澄清提问
```

### 2.1 Stage 0：多挂起项不阻断新话题的仲裁细节

当同一会话中同时存在多个未过期的 `awaiting_input`（例如 `ha` 等待选择“客厅主灯还是筒灯”，同时 `uclaw` 等待确认“是否移动 28 份发票”），且用户未通过 UI 卡片传入 `interruptId` 时：

1. **新话题放行优先：** 先通过确定性特征（携带新 `paths` / `mentions` / `experts`）及指令判定检查是否为独立新指令（如“把书房灯关了”“今天天气怎么样”）。一旦确认为新指令，**绝不因存在多个挂起项而拦截用户**，直接放行至 Stage 1/2，原有挂起项在各自有效期内继续保留。
2. **回答唯一性匹配：** 当输入确系简短回答或取消词时：
   - 先用各挂起项登记的结构化选项集做精确/同义词唯一定位（例如“按开票月份”仅命中 `uclaw` 归档选项，不命中 `ha` 灯具候选），唯一命中时直接定向恢复；
   - 仅当“确认 / 取消 / 第二个”同时可解释为消费多个挂起项时，Master 返回焦点消歧提问（附各项简短标题供点击或语音指明），不消费任一挂起项。

### 2.2 Stage 1：为什么不用 `SemanticSpan` 判整句覆盖，以及 `FastPathGuard` 规范

核查 `1130` 基线 `semantic_interpreter/tool_call_nlu.rs` 可知：`ToolCallNluResponse` 仅返回单意图 `{ route, intent_name, args, confidence }`，不含整句从句边界；而运行时 `SemanticSpan` 仅针对需原文定位的字符串槽生成，像“下一首”“暂停”“调高音量”等纯动作/枚举指令并无覆盖全句的槽位 span。因此**不能用 `SemanticSpan` 判断整句覆盖**。

Stage 1 采用可精确实现、零模型开销的 **`FastPathGuard` + `Primary NLU` 双重条件**：

1. **`FastPathGuard`（纯本地确定性规则，配置于 `config/master/fast_path_guard.toml`，覆盖 `zh-Hans / en / de`）：**
   - **表面载荷为空：** `paths`（`AttachmentRef` 列表）、`mentions`（富文本 `UserMessageMention`，含 `@专家` 与 `/工具`）、`skills`、`experts` 均为空；
   - **无复合分句连接符：** 归一化文本中不含跨句并列/顺承连接模式（如分号/多句号谓语并列，或词表中的 `顺便`、`然后`、`再帮我`、`同时`、`并且`、`完了之后`、`and then`、`also help me`、`danach`、`außerdem` 等）；
   - **无外部专有域强锚点词：** 不含明确指向文件/相册/文档整理的名词锚点（如 `发票`、`文件夹`、`下载目录`、`归档`、`去重`、`压缩包`、`相册`、`PDF`、`表格` 等）。
2. **`Primary NLU` 准入：** `FastPathGuard` 通过后调用一次 `Primary NLU`：
   - 若返回 `route == "SUPPORTED_TOOL"` 且通过 HA 既有 `tool_contract` schema 校验（无论是否有字符串槽，故“下一首”“关客厅灯”均直接命中），立即走 HA 快路径；
   - 若 `FastPathGuard` 拦截（如“下一首顺便把下载目录整理一下”），直接进入 Stage 2 `MasterRouter`，防止单意图 NLU 只吞掉前半句“下一首”而静默漏掉后半句文件任务。同时算法评测集将跨 Agent 复合句纳入 `Primary NLU` 的 `COMPLEX_QUERY` 回归集作为双保险。

---

## 3. Stage 2：算法 `MasterRouter` 接口契约

### 3.1 输入上下文边界（Prompt Injection 防护）与当前接线状态

> **当前代码基线标注（2026-11-24 真机验证更新）：** 默认 Stage 2 路由已切换为 **`NluBoundaryMasterRouter`**（复用 Stage 1 `ha_nlu_serv` 结果与 `ToolBindingCatalog::supported_tool_names()`，0 次 4B LLM 路由调用，已输出 `master.route` 结构化阶段日志）。下述为可选增强型 LLM 路由器（`LlmMasterRouterClient`）的完整目标态 `MasterRouterInput` 合同（详见 [模块 6：算法路由契约与评测门禁](06-master-router-eval-and-contract.md)）。当前主干已接线 `utterance / normalized_utterance / locale / uliya_surface (hasAttachments, mentionsUclaw, skillsCount, uclawAllowed, precomputedNluHaDomainHit) / registered_agents / shared_space_aliases`；**`recentPublicTurns`（近期公开轮次摘要）与细粒度 `mentions / attachmentsSummary` 详情为下一阶段 HA × 算法联调优先补齐项**，以支撑跨轮指代准确路由。

传入 `MasterRouter` 的输入严格限制为有界结构化元数据（上限 `2,048 tokens`），其中客户端附件仅传入脱敏类型与目录名摘要，不读取文件正文：

```json
{
  "utterance": "找出昨晚十点门口有人经过的监控片段，存到家庭相册",
  "locale": "zh-Hans",
  "channel": "web_uliya",
  "uliyaSurface": {
    "mentions": [
      { "kind": "expert", "id": "photo-agent", "label": "相册整理" }
    ],
    "experts": [],
    "skills": [],
    "attachmentsSummary": [
      { "type": "folder", "fileCategory": "folder", "hasFileId": true, "hasFolderPath": true }
    ]
  },
  "registeredAgents": [
    { "id": "ha", "domains": ["smart_home", "surveillance", "music_control", "ipc", "device_knowledge"] },
    { "id": "uclaw", "domains": ["file_management", "photo_album", "video_library", "document_qa", "system_security"] }
  ],
  "recentPublicTurns": [
    { "role": "user", "text": "..." },
    { "role": "assistant", "text": "...", "publicRefTypes": ["photo_album"] }
  ],
  "sharedSpaceAliases": [
    { "alias": "孩子房", "canonicalRoom": "次卧" }
  ]
}
```

### 3.2 输出结构化合同与原话否定/依赖完备性校验（`MasterRouteDecision`）

模型输出经 `homeagent-runtime` 内置 `jsonschema` 严格校验。为彻底解决（1）“原话包含否定词‘整理发票，不要关书房灯’而模型改写出肯定指令”以及（2）“空白折叠后归一化文本坐标与原文坐标错位（如 `整理   发票，关书房灯`）”，**模型仅在 `InputPreprocessor` 归一化文本上输出精确分句切片 `normalizedClauseText`（不让大模型手算字符或字节下标），由 Runtime 通过现有 `OffsetMap`（`preprocess.rs:84`）确定性还原为原始 `originalUtterance` 的 UTF-8 字节区间 `originalByteSpan`**：

```json
{
  "decisionKind": "composite",
  "steps": [
    {
      "stepId": "s1",
      "targetAgent": "ha",
      "normalizedClauseText": "找出昨晚十点门口有人经过的监控片段",
      "occurrenceIndex": 0,
      "polarity": "affirmative",
      "instruction": "查找昨晚十点门口有人经过的监控片段",
      "dependsOn": [],
      "consumeArtifactsFrom": [],
      "expectedArtifactType": "surveillance_clip",
      "forwardClientResources": false,
      "forwardUliyaSurface": false
    },
    {
      "stepId": "s2",
      "targetAgent": "uclaw",
      "normalizedClauseText": "存到家庭相册",
      "occurrenceIndex": 0,
      "polarity": "affirmative",
      "instruction": "将上一步找到的监控片段存入家庭相册",
      "dependsOn": ["s1"],
      "consumeArtifactsFrom": ["s1"],
      "expectedArtifactType": null,
      "forwardClientResources": true,
      "forwardUliyaSurface": true
    }
  ]
}
```

在冻结计划与派发任何步骤前，Runtime 依次执行以下确定性准入校验（任一条失败均拒绝自动派发，按安全澄清或错误返回）：

| `decisionKind` | Runtime 确定性准入校验规则 |
| --- | --- |
| `single` | 1. `targetAgent` 存在于已注册 `registeredAgents` 目录，且满足当前 `(subject_kind, security_tier)` 权限门禁；<br>2. 若 `paths`（`AttachmentRef`）非空而 `targetAgent == "ha"`，拒绝直通并转为 `clarify` 或 `composite`（防止静默丢失选中附件）；<br>3. 若 `mentions`（`@专家` / `/工具`）或 `experts` 非空且 `targetAgent == "ha"`，转入 3.3 节冲突处理。 |
| `composite` | **冻结前必须同时满足以下 6 项完备性校验：** <br>1. **有界无环拓扑：** `2 <= steps.len() <= 4`，`stepId` 唯一，DAG 拓扑排序无环且关键路径长度 `<= 3`；<br>2. **目标注册与核验门禁：** 每个 `step.targetAgent` 均在 `registeredAgents` 已注册，且满足当前 `(subject_kind, security_tier)` 准入（例如 `device_public` / `unverified_voice` 禁止指向私密域 Agent）；<br>3. **产物依赖闭包（`consumeArtifactsFrom ⊆ dependsOn`）：** `consumeArtifactsFrom` 引用的每一个前驱 `stepId` **必须同时声明在 `dependsOn` 中**，且对应前驱步骤声明了非空的 `expectedArtifactType`，严禁在产物生成前并发提前派发消费步骤；<br>4. **统一 `OffsetMap` 坐标映射与否定/条件拦截：** Runtime 在同一份 `normalized_text` 中按 `occurrenceIndex` 精确定位 `normalizedClauseText` 得到归一化 UTF-8 字节区间 `[norm_start, norm_end)`（找不到或重叠直接拒绝），并在 `normalized_text` 同一坐标空间扫描紧邻 `norm_start` 之前的同分句前缀（命中 `不要 / 别 / 不用 / 无需 / 禁止 / 切勿 / don't / do not / never / nicht / kein` 等否定词直接拦截）；`polarity == "negated"` 的子句予以剔除，未获原生支持的 `"conditional"` 子句转入 `clarify`；随后**通过 `OffsetMap` 将 `[norm_start, norm_end)` 确定性映射为原始 `originalUtterance` 的 UTF-8 字节区间 `originalByteSpan: [startByte, endByte)`**，连同完整 `originalUtterance` 与精确切片 `originalUtterance[startByte..endByte]` 传给目标 Sub-Agent（`HaDomainSubAgent` 直接在该原文切片与原话上下文上做语义准入，不盲信孤立 `instruction`）；<br>5. **客户端附件不丢失：** 若请求携带非空 `paths`，至少有一个支持附件的步骤声明 `forwardClientResources == true`；<br>6. **同目标折叠：** 若剔除非执行约束后剩余步骤指向同一 `targetAgent`（或仅剩 1 步），自动折叠为 `single` 交由该 Agent 原生处理。 |
| `clarify` | 领域归属歧义、条件未决或 `@Expert` 冲突时返回，由 Runtime 渲染标准澄清模板并登记 Master 级挂起项。 |
| `unsupported` | 整句超出所有已注册 Agent 能力边界时，返回确定性不支持提示。 |

### 3.3 实机重叠能力排他归属与 `@Expert` / `/Tool` 冲突判定（对应 Spec P1、P4）

实机核查 `uclaw v1.0.0`（`737b857b`）确认：其内置 `media-agent`（含 `ug-media-music-control`、`ug-media-video-control`）与 `security-monitor-agent`（含 `event-understanding`、`event-evidence`）与 HA 既有音乐、监控域存在能力交叉；同时实测其内置 `fastintent/domain-router` 对智能家居返回 `unknown (0.994)`、对“查监控片段存相册”仅返回单域 `monitor (0.999)`。A36/A37 在 `MasterRouter` 目录配置中强制冻结以下排他边界：

| 业务能力切面 | 唯一归属 Sub-Agent | 边界依据与跨 Agent 衔接规则 |
| --- | --- | --- |
| 智能家居控制、跨空间通话/播报（`smart_home`、`ipc`）、设备硬件说明（`device_knowledge`） | `ha` | 全部走 `HaDomainSubAgent` 确定性 Grounding 与权限链路。 |
| 端侧音乐播放控制、音量/上下首/输出端路由（`music_control`） | `ha` | 保持 A35 442 条语义与 `ug-music-cli` 确定性门禁及端侧播放路由；A36/A37 下不路由至 UClaw `ug-media-music-control`。 |
| 实时摄像头查看、云台控制、按时间/事件检索监控片段（`surveillance`） | `ha` | 保持 `ug-surveillance-cli` 原始 CLI 验收面；当用户进一步要求“将片段存入家庭相册/归档目录”时，由 `ha` Step 1 导出受控文件引用再交 `uclaw` Step 2 归档。 |
| NAS 文件管理与批处理、相册聚类/建集、影视海报墙与媒体库整理、个人文档问答、IM 外部渠道 | `uclaw` | 复用 UClaw `file-agent`、`photo-agent`、`media-agent`（媒体库管理）、`document-agent`、`knowledge-agent` 与自有检索索引。 |

针对客户端通过 `message.content` 的 `UserMessageMention`（`kind: "expert" | "tool"`）或兼容字段 `experts[]` 提交的显式选择，Runtime 统一归并为 `effective_mentions` 执行确定性冲突处理：

| 用户请求形态 | `effective_mentions`（`@Expert` / `/Tool`） | Master 确定性处理行为 |
| --- | --- | --- |
| 单域 UClaw 任务（如“按月整理发票”） | `@file-agent` 或 `/工具` | 直通 `uclaw`，原样保留富文本 `UserMessageMention` 与 `experts`。 |
| 跨 Agent 复合任务（如“整理发票，顺便关书房灯”） | `@file-agent` | 允许复合编排：`mentions / experts` **仅绑定并转发给 `uclaw` 子步骤**，`ha` 子步骤忽略该提示执行关灯。 |
| 纯 HA 任务（如“把客厅灯关了”） | `@media-agent` 或 UClaw `/工具`（冲突） | **不静默忽略 `@` 或 `/` 执行设备动作**：返回 `Clarify` 提示用户“当前指定了影音/文件工具，是否直接为你关闭客厅灯？”（用户确认后基于原准入意图执行）。 |

---

## 4. 有界编排状态机、外部回执安全边界与持久化

### 4.1 调度与外部回执安全规则

1. **派发前冻结计划：** 无论单域还是复合轮次，路由判定完成后立即将不可变计划写入 `master_turn_plans`（含确定的 `targetAgent` 与 `sub_task_id = tsk_{parent_turn_id}_{step_index}`），随后再发起调用。
2. **算力优先级与双期限传递：**
   - 同批无依赖步骤优先启动进程内确定性 `ha` 步骤，再并发/紧接调度 `uclaw` 步骤；
   - 调用外部 `uclaw` 时，同时下发同步流窗口 `x-interactive-deadline-unix-ms`（默认 `45s`，通过 `[dependencies.uclaw].interactive_deadline_ms` 可配置）与后台租约 `x-background-ttl-ms`（有 `thread_id` 的顶层步骤默认 30min；串行前驱步骤或**无 `thread_id` 的即时请求强制传 `0` 禁止转后台**，确保后台通知始终具备合法公共会话归宿）。
3. **串行产物传递与早停：** 前驱步骤 `s1` 完成后，校验预期类型的非空 `Artifact` 并转换为后继步骤 `s2` 的 `ResourceRef`；若 `s1` 返回 `Failed`、空产物或 `InputRequired`，立即停止或挂起 `s2`。
4. **严禁外部回执触发新增设备动作（消除注入风险）：**
   - 若外部 Sub-Agent 在终态中返回 `partial_declined`（表示部分请求超出其业务边界），**Master 绝对不允许根据外部返回的任何文本自动创建或追加 `ha` 子步骤**；
   - Master 仅如实向用户报告已完成部分与外部未受理说明（若用户在下一轮重新发出明确指令或点击基于原话生成的确认项，再走正常顶层准入执行）。

### 4.2 不可变计划、64 位中断映射、独立队列 Outbox 与影子清理表（5 张本地状态表）

HA 本地 SQLite 维护五张运行状态表（对齐 `crates/adapters/adapter-store-sqlite/src/master_state.rs`），分别解决：（1）无 `threadId` 兼容与路由不可变冻结；（2）**64 位十六进制北向 `public_interrupt_id` 与外部任意格式 `remote_interrupt_id` / `remote_run_id` 的双向持久映射，以及进程崩溃后 `foreground_running` 孤儿恢复**；（3）**按独立 `notice_id` 逐条排队的 `master_outbox_notices` 表（带指数退避与 24 次死信列 `dead_lettered_at_ms`）**，彻底消除单槽位下“前序通知迟到 ACK 把刚覆盖写入的后续终态通知误标为已发布”的竞态漏洞；（4）**Phase 1 外部 Sub-Agent 影子线程与粘性附件隔离表 `master_subagent_threads`**；（5）**影子线程删除异步持久重试队列 `master_pending_shadow_deletes`**，防止网络抖动或 UClaw 暂不可达时产生远端孤儿影子线程：

```sql
-- 1. Master 轮次冻结计划表（派发任何 Sub-Agent 前写入；支持无 thread_id 的即时请求）
CREATE TABLE master_turn_plans (
    parent_turn_id      TEXT PRIMARY KEY,
    owner_id            TEXT NOT NULL,
    scope_key           TEXT NOT NULL,  -- 'thread:{thread_id}' 或 'session:{session_id}'
    thread_id           TEXT,           -- 允许 NULL（兼容无 threadId 的已认证即时请求）
    security_tier       TEXT NOT NULL CHECK (security_tier IN ('verified', 'unverified_voice', 'device_public')),
    request_digest      TEXT NOT NULL,
    plan_json           TEXT NOT NULL,  -- 不可变的 Single / Composite 步骤定义与依赖图
    step_outcomes_json  TEXT NOT NULL,  -- 各 stepId 按步合并的终态与 Artifact 快照（支持中断恢复跳过已完成步骤）
    plan_status         TEXT NOT NULL,  -- 'running' | 'awaiting_input' | 'background_running' | 'completed' | 'failed'
    created_at_ms       INTEGER NOT NULL,
    expires_at_ms       INTEGER NOT NULL
);

-- 2. 活动子任务、远端 Run/中断双向映射与续接 Run 绑定表
CREATE TABLE master_subtask_bindings (
    sub_task_id             TEXT PRIMARY KEY,
    public_interrupt_id     TEXT UNIQUE CHECK (public_interrupt_id IS NULL OR length(public_interrupt_id) = 64), -- 对外北向 64 位小写 hex Token
    remote_interrupt_id     TEXT,           -- 对南向 Sub-Agent 原始 interruptId（如 'int_019a8c99'）
    remote_run_id           TEXT,           -- Phase 1 AG-UI v2 远端 runId（用于 query / resume / cancel 及幂等重连）
    northbound_run_id       TEXT,           -- 同步挂起为 parent_turn_id；后台转挂起为新铸造的 continuation_run_id
    parent_turn_id          TEXT NOT NULL REFERENCES master_turn_plans(parent_turn_id) ON DELETE CASCADE,
    owner_id                TEXT NOT NULL,
    scope_key               TEXT NOT NULL,
    thread_id               TEXT,
    security_tier           TEXT NOT NULL CHECK (security_tier IN ('verified', 'unverified_voice', 'device_public')),
    locale                  TEXT NOT NULL DEFAULT 'zh-Hans',
    step_id                 TEXT NOT NULL,
    sub_agent_id            TEXT NOT NULL,  -- 'ha' | 'uclaw'
    binding_state           TEXT NOT NULL,  -- 'foreground_running' | 'awaiting_input' | 'background_working' | 'cancel_pending' | 'consumed' | 'canceled' | 'expired'
    interrupt_kind          TEXT,           -- 'tool_approval' | 'dynamic_form' | 'disambiguation'
    interrupt_prompt        TEXT,
    interrupt_payload_json  TEXT,
    poll_interval_ms        INTEGER,
    background_deadline_ms  INTEGER,
    cancel_attempts         INTEGER NOT NULL DEFAULT 0,
    expires_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
);
CREATE INDEX idx_subtask_bindings_scope_active
    ON master_subtask_bindings(owner_id, scope_key, security_tier, binding_state);

-- 3. 独立追加型跨进程通知 Outbox 队列（每条事件独立 notice_id 确认，绝不覆盖未确认事件）
CREATE TABLE master_outbox_notices (
    notice_id           TEXT PRIMARY KEY, -- 确定性键：'{sub_task_id}:interrupt:{public_interrupt_id}' 或 '{sub_task_id}:terminal'
    sub_task_id         TEXT NOT NULL REFERENCES master_subtask_bindings(sub_task_id) ON DELETE CASCADE,
    owner_id            TEXT NOT NULL,
    thread_id           TEXT NOT NULL,
    security_tier       TEXT NOT NULL CHECK (security_tier IN ('verified', 'unverified_voice', 'device_public')),
    notice_kind         TEXT NOT NULL CHECK (notice_kind IN ('bg_interrupt', 'bg_terminal')),
    payload_json        TEXT NOT NULL,
    attempt_count       INTEGER NOT NULL DEFAULT 0,
    next_attempt_at_ms  INTEGER NOT NULL,
    published_at_ms     INTEGER,          -- 仅按 WHERE notice_id = ?1 AND published_at_ms IS NULL 独立确认
    dead_lettered_at_ms INTEGER,          -- 超过 24 次指数退避仍失败时标记死信，停止无限重试循环
    created_at_ms       INTEGER NOT NULL
);
CREATE INDEX idx_master_outbox_pending
    ON master_outbox_notices(next_attempt_at_ms)
    WHERE published_at_ms IS NULL;

-- 4. Phase 1 外部 Sub-Agent 影子线程映射与差量/轮换同步状态表（按 security_tier 硬隔离）
CREATE TABLE master_subagent_threads (
    owner_id                    TEXT NOT NULL,
    scope_key                   TEXT NOT NULL,          -- 'thread:{thread_id}'、'ephemeral:{session_id}' 或 'session:{session_id}'
    thread_id                   TEXT,                   -- 公共 thread_id；无线程请求为 NULL
    security_tier               TEXT NOT NULL CHECK (security_tier IN ('verified', 'unverified_voice', 'device_public')),
    sub_agent_id                TEXT NOT NULL,          -- 'uclaw'
    remote_thread_id            TEXT NOT NULL,          -- 外部 Sub-Agent 内部影子 threadId
    synced_content_revision     INTEGER NOT NULL DEFAULT 0,
    synced_mutation_revision    INTEGER NOT NULL DEFAULT 0, -- 检测原位重生成/删除后触发影子线程轮换重建
    synced_public_message_seq   INTEGER NOT NULL DEFAULT 0, -- 纯追加模式下精确定位未同步的公开轮次
    has_sticky_attachments      INTEGER NOT NULL DEFAULT 0 CHECK (has_sticky_attachments IN (0, 1)),
    expires_at_ms               INTEGER,                -- 无线程作用域强制非空（<= 30 分钟）
    updated_at_ms               INTEGER NOT NULL,
    CHECK (
        (thread_id IS NOT NULL AND scope_key = 'thread:' || thread_id)
        OR (
            thread_id IS NULL
            AND (scope_key LIKE 'ephemeral:%' OR scope_key LIKE 'session:%')
            AND expires_at_ms IS NOT NULL
        )
    ),
    PRIMARY KEY (owner_id, scope_key, security_tier, sub_agent_id)
);

-- 5. 影子线程删除持久重试队列（由 MasterBackgroundWorker 异步排空）
CREATE TABLE master_pending_shadow_deletes (
    delete_id           TEXT PRIMARY KEY,
    owner_id            TEXT NOT NULL,
    sub_agent_id        TEXT NOT NULL,
    remote_thread_id    TEXT NOT NULL,
    attempt_count       INTEGER NOT NULL DEFAULT 0,
    next_attempt_at_ms  INTEGER NOT NULL,
    created_at_ms       INTEGER NOT NULL
);
CREATE INDEX idx_master_pending_shadow_deletes_due
    ON master_pending_shadow_deletes(next_attempt_at_ms);
```

**双向中断 Token 派生与队列确认规则：**

- **北向 64 位 Hex Token 映射：** 收到外部 Sub-Agent 的 `remote_interrupt_id` 时，Master 计算 `public_interrupt_id = hex(sha256("ugreen-subagent-interrupt-v1:" || sub_task_id || ":" || remote_interrupt_id))`（固定 64 位小写十六进制；进程内 `ha` 原生已是 64 位 hex，可直接恒等保存）。北向 SSE 与确认卡一律下发 `public_interrupt_id`；恢复时 Master 查表还原出 `(remote_run_id, remote_interrupt_id)` 交 `SubAgentPort::resume` 执行。
- **独立 `notice_id` 杜绝迟到 ACK 漏发：** 后台转待确认时插入行 `notice_id = '{sub_task_id}:interrupt:{public_interrupt_id}'`；用户恢复完成或取消时插入**另一条新行** `notice_id = '{sub_task_id}:terminal'`（`ON CONFLICT(notice_id) DO NOTHING`）。即便前一条中断卡投递的迟到响应在终态入队后才返回，其 `UPDATE ... WHERE notice_id = ?1 AND published_at_ms IS NULL` 也只更新中断卡自身行，后续终态通知不受丝毫影响。

---

## 5. 基于真实回执的对外回复汇总规则

复合任务结束（或阶段性挂起）时，Master 按确定性结构化模板拼装各步骤的权威输出，不使用生成式模型自由改写事实：

| 步骤组合终态示例 | 对外统一呈现与 `session_public` 记录规则 |
| --- | --- |
| `s1(HA): Completed` + `s2(UClaw): Completed` | 按执行顺序分段组合双方终态回复正文（语音渠道用自然连接词拼接简洁播报版；Uliya 渠道保留双方结构化结果块与分段文本），完成 `TurnAdmissionRepository::complete`。 |
| `s1(HA): Completed` + `s2(UClaw): InputRequired` | 明确呈现已完成项（“已关闭客厅灯。”），紧接原样透出 `s2` 的澄清问题与交互选项卡片；整轮状态标为 `awaiting_input`。 |
| `s1(HA): Completed` + `s2(UClaw): AcceptedBackground` | 呈现已完成项及后台受理说明（“已关闭客厅灯；下载目录整理已在后台启动，完成后通知你。”），登记 `background_working` 绑定并完成当轮公开回执。 |
| `s1(HA): Completed` + `s2(UClaw): Failed(PERMISSION_DENIED)` | 如实分段报告：“已关闭客厅灯；文件整理未能执行：当前账号无该目录访问权限。”严禁因 `s2` 失败谎报关灯失败，也严禁隐藏 `s2` 错误。 |
| `s1(HA): Empty/Failed` → `s2(UClaw): SkippedByPrecondition` | 仅报告前因与跳过结论：“昨晚十点门口未找到有人经过的监控片段，因此未向家庭相册添加内容。” |

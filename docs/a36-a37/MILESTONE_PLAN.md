# A36/A37 HA 与 UClaw 融合方案 — 4 周跨团队开发与测试里程碑计划

**版本：** v1.1（对接 v7.4 团队开发基线 · 2026-11-24 真机验证校准） · **周期：** 2026-11-23 ～ 2026-12-18（4 周） · **总 Owner：** HA-Agent 团队  
**关联基线文档：** [Spec](SPEC.md) · [Design](DESIGN.md) · [分块详细设计索引](detailed/README.md) · [模块 6：算法路由契约与评测门禁](detailed/06-master-router-eval-and-contract.md)

---

## 1. 4 周交付边界与起点状态

### 1.1 当前起点（M1 底座就绪 ＋ 2026-11-24 `HA100-9395` 真机旁路 POC 已打穿）

截至 **2026-11-24**，基础架构主干已完成编码、全量门禁验证并在 **`HA100-9395` 真机** 上完成了 Master Agent + 进程内 HA-Agent + 真机 `uclaw_serv` + `ug-agent-sessiond` 的端到端实测验证：

- **`agent-session-service`（`ug-agent-sessiond`）**：四分区 SQLite、三路 UDS（`ha.sock / uclaw.sock / admin.sock`）、`SO_PEERCRED`、两阶段 CAS 重生成、后台通知与真机 `public_threads / public_messages`（含 `executed_agents_json: ["ha","uclaw"]`）落库已实机通过；
- **`ha_agent`（`feat/master-orchestrator-agui-1130`）**：
  - **NLU 优先二元域边界路由（`NluBoundaryMasterRouter`）** 已落地并真机验证：明确属 HA 域（`ToolBindingCatalog::supported_tool_names()`）走 Stage 1 快路径（实测路由 **`78ms`**、端到端 **`353ms`**），非 HA 域直接交由 `uclaw`（实测路由 **`2–76ms`**，**`0` 次 4B LLM 路由调用**），跨 Agent 无锚点复合句逐句 NLU 路由 **`208ms`** 单轮双 Agent 打穿，否定句零误控，`[Prior thread context]` 跨 Agent 桥接与影子树级联删除全通；
  - `adapter-subagent-agui` 已支持 **UDS 优先 + Loopback TCP 自动回落**，且默认交互窗口校准为 **`45s`**（`interactive_deadline_ms` 可配置）；
- **真机 POC 暴露的 4 项跨团队待收敛单（已纳入 W1–W2 追踪）**：
  1. **【UClaw + AIconsole · P1】** `uclaw` 内部 `claw → file-agent` 委派调用 `aiconsole_serv` (`Qwen3.5-4B-llm`) 触发 `HTTP 500: "slot 6 out of range [0,6) for model \"Qwen3.5-4B-llm\""`，导致文件/目录查询子任务失败；
  2. **【UClaw · P0】** 真机 `uclaw_serv` 当前监听 TCP `*:18080`，`/volume2/@uclaw/http/` 目录为空无 `.sock`（HA 侧已做 UDS 优先 + TCP 回落兼容，需在 W1 锁定生产 UDS 交付节奏）；
  3. **【UClaw · P1】** Master 派发至 UClaw 后，UClaw 内部仍重复执行 `domain-fastintent` + `domain-llm`（增加 `+1.6s` 首字时延），需在 W2 协商影子树跳过重复域路由；
  4. **【HA-Agent + 算法 · P1】** ① `ha_agent-a36-dev` 需在 W1 合入 `release_A35_20261130` 最新提交以启用 `query_device_status` / `robot_vacuum_control`；② 算法需针对真机 NLU 漏召回（如“关闭卧室空调”→`OTHER`、“今天有没有监控事件”→`COMPLEX_QUERY`）与误召回（如“总结工作报告pdf”→`query_daily_report`）迭代 `ha_nlu_serv` HA 域边界精度。

### 1.2 4 周范围红线（防范围蔓延）

| 范围类别 | 具体内容 | 处置结论 |
| --- | --- | --- |
| **4 周必达目标（Phase 1 RC）** | 1. **算法路由达标**：单域 HA 零退化、单域 UClaw 高召回低首响、跨 Agent 并列与首批串行准确拆解、安全红线 `0%` 误执行；<br>2. **HA × UClaw 真机协同打穿**：单域双快路径、审批（`tool_approval`）/动态表单（`ask_user`）/长任务后台确认卡、跨 Agent 连续对话与首批串行产物（监控片段 → 相册）；<br>3. **端到端上线闭环**：`agent-gateway` 组 A/B 分流与语音核验隔离、Uliya/语音客户端适配、`ug_agent_session_serv.service` 打包、端侧压测与故障注入通过。 | **4 周硬目标（M1.5 → M4）** |
| **明确不绑入 4 周阻塞路径（Phase 2）** | UClaw 内部 Drizzle 存储迁入 `SessionMemoryProvider`（`uclaw.sock`）、`kruntime` 虚拟盘 `MEMORY.md` 改造、原生 `A2A-Lite` 服务端开发。 | **W3 方案评审、W4 冻结接口契约与下阶段排期**，不阻塞 4 周上线 |

---

## 2. 跨团队责权矩阵（Owner 主导协同）

| 团队 | 角色定位 | 4 周核心交付职责 |
| --- | --- | --- |
| **HA-Agent 团队** | **总 Owner / 集成主导** | 统筹跨团队里程碑与联调；补齐 `MasterRouterInput v1.2`（近期历史/附件详情）、`HaDomainSubAgent` 跨步产物导出、离线评测工具 `eval_master_router.py`、真机 UClaw 校准、`ug-agent-sessiond` 打包对接与端到端压测封版。 |
| **算法团队** | **核心协同方（路由精度 Owner）** | 冻结域边界标注口径；建设 8 类三语黄金评测集（`>= 1,200` 条）；交付单域轻量域判别方案与 Stage 2 复合拆解微调模型；推动 Stage 0 语义仲裁，确保分层评测门禁与端侧 P95 时延达标。 |
| **UClaw 团队** | **核心协同方（外部执行 Owner）** | 保障 `HA100-9395` `uclaw_serv.service` 稳定基线；配合 Phase 1 真机 6 条线协议核验、跨进程文件 ACL、端侧算力优先级调优与账号重置联动；W3–W4 协同冻结 Phase 2 `A2A-Lite` + `SessionMemoryProvider` 契约。 |
| **`agent-gateway`（Go）** | **关键路径支撑方** | 基于 `release_A35_20261130` 交付组 A/B 静态路由、富文本/附件/恢复载荷无损透传、`x-country` 地域头兜底、语音 `VerificationTier` 线程隔离与 IM 入站转发。 |
| **Uliya 前端 & 语音客户端** | **交互承接方** | 接入后台确认卡（`ugreen.subagent.interrupt`）与 `continuation_run_id` `/resume`、复合终态与未知态（`Indeterminate`）展示、无屏语音后台受理与多挂起聚焦交互。 |
| **固件 / 平台运维** | **部署支撑方** | 落地 `ug_agent_session_serv.service` 启停编排、UID `SO_PEERCRED` 白名单配置、动态 `storage_path` 校验、本地推理队列优先级与账号注销清理脚本。 |
| **QA 团队** | **质量门禁方** | 参与黄金评测集验收，主导 M2–M4 实机回归、A35/A36 双形态验收、故障注入与并发压测签核。 |

---

## 3. 四周里程碑总览与关键路径

```mermaid
flowchart LR
    M1["M1 底座 + 真机旁路POC跑通 (11/24 已达成)"] --> W1["W1: M1.5 边界冻结 + 1130合入 + 遗留单建单 + 300条种子集 (11/27)"]
    W1 --> W2["W2: M2 单域全栈上机 + 路由v1 + Gateway/Sessiond到位 (12/04)"]
    W2 --> W3["W3: M3 复合/审批/长任务打穿 + 路由v2封版 (12/11)"]
    W3 --> W4["W4: M4 压测/故障注入/A35零退化 + RC封版 + Phase2冻结 (12/18)"]
```

| 周次 | 日期 | 里程碑 | 本周硬出口标准（Go / No-Go 验收红线） |
| :--- | :--- | :--- | :--- |
| **W1** | `11/23 – 11/27` | **M1.5：边界冻结 + 真机遗留收口 + 评测摸底** | 1. 11/24 启动会签字冻结 P1–P5 边界、NLU 优先二元路由方案与首批串行组合清单（限 1–2 个）；<br>2. **真机进展**：纯 HA 快路径（`78ms` 路由）、非 HA 域直转 UClaw、无锚点跨 Agent 复合、否定防误控、`[Prior thread context]` 桥接与影子树删除已在 `HA100-9395` 跑通；W1 剩余收口为：① `ha_agent-a36-dev` 合入 `release_A35_20261130` 开放 `query_device_status`；② 推动 UClaw/AIconsole 修复 `file-agent` `slot 6 out of range [0,6)` 并补测附件/审批/表单/后台/取消剩余链路；③ 锁定 UClaw 生产 UDS 交付节奏；<br>3. 算法产出 **300+ 条种子评测集**（覆盖 `C1–C8`）并完成现网 `ha_nlu_serv` HA 域漏召回/误触发首轮摸底。 |
| **W2** | `11/30 – 12/04` | **M2：单域双快路径全栈联调 + 路由模型 v1** | 1. `ug-agent-sessiond`（`systemd` + `SO_PEERCRED`）与 `agent-gateway`（组 A/B + 无损透传 + `x-country` + 语音分级）在 `HA100-9395` 部署就位（Gateway 测试包 **12/02 前交付**）；<br>2. 端到端单域双快路径验收通过：纯 HA 语音零退化、纯 UClaw 流式/`@专家`/附件/重生成通过、低核验持高核验 `runId` 全入口 `403`；<br>3. HA 完成 `MasterRouterInput v1.2`（`recentPublicTurns` + `mentions` + `attachmentsSummary`）与 `eval_master_router.py`；<br>4. 算法交付 **路由模型 v1**，在 `>= 800` 条评测集跑出首轮量化指标，并完成首轮端侧并发算力摸底。 |
| **W3** | `12/07 – 12/11` | **M3：复合/审批/长任务闭环 + 路由封版 v2** | 1. **12/10（周四）路由模型 v2 达标封版**：在 `>= 1,200` 条三语黄金集上通过 [模块 6 §5](detailed/06-master-router-eval-and-contract.md#5-分层上线门禁指标拒绝单一总准确率) 分层门禁（安全误执行 `0%`、A35 442 条 `100%`、HA 误转 `< 0.5%`、UClaw 召回 `>= 95%`、半句漏吞 `< 3%`）；<br>2. 跑通真机跨 Agent 并列复合（关灯+整理发票）、首批串行产物（`surveillance_clip` → 家庭相册）、真机 `tool_approval / ask_user` 后台确认卡（`continuation_run_id`）及多挂起新话题放行；<br>3. Uliya 与语音客户端完成卡片与终态接入，进入全面提测。 |
| **W4** | `12/14 – 12/18` | **M4：故障注入、压测、RC 封版 + Phase 2 冻结** | 1. 全量故障注入验收通过（强杀 `ha_agent` 孤儿恢复、断流防重、停 `ug-agent-sessiond` 禁双写、权限穿透全拦截）；<br>2. 端侧并发压测达标（UClaw 后台跑长任务期间，远场语音控灯 P95 时延达标，无推理饿死）；<br>3. A35 独立配置与 A36/A37 融合配置双形态回归通过，**12/18 发布 RC 版本**；<br>4. HA 与 UClaw 团队签字冻结 **Phase 2（`A2A-Lite` + `SessionMemoryProvider`）接口契约与迭代排期**。 |

---

## 4. 分周详细执行清单

### Week 1（11/23 – 11/27）：对齐边界、打穿真机协议、建立评测基线

| 团队 | 本周必达事项 | 截止日 |
| :--- | :--- | :--- |
| **HA-Agent（Owner）** | • 主持 11/24 启动会，收敛第 5 节 6 项签字项；<br>• 在 `HA100-9395` 部署 `ha_agent` + `ug-agent-sessiond`，直连真机 `uclaw_serv.service` 实测 6 条协议链路及 `[Prior thread context]` 前缀影响；<br>• 补齐 `agent-session-service` 远端仓推送、`arm64/amd64` 编译打包与 `ug_agent_session_serv.service` 草案。 | `11/27` |
| **算法团队** | • 冻结三语 `C1–C8` 标注口径与重叠域排他样本规范；<br>• 产出 **300+ 条种子评测集**；<br>• 在目标端侧模型上跑通首轮路由精度与 P95 时延摸底，确定单域 UClaw 走轻量域判别（扩展 Primary NLU 或独立小分类器）的技术路线。 | `11/27` |
| **UClaw 团队** | • 锁定 `HA100-9395` `uclaw v1.0.0` 联调镜像版本，配合 HA 完成真机线协议核验；<br>• 对实测暴露的阻断性线差异或前缀干扰给出最小修复排期；<br>• 与 HA 敲定监控片段导出目录跨进程读取（`uid=995`）ACL 方案。 | `11/27` |
| **Gateway / 客户端 / 运维** | • `agent-gateway` 基于 `release_A35_20261130` 启动组 A/B、无损透传与语音分级开发；<br>• Uliya/语音确认后台卡片（`ugreen.subagent.interrupt`）与未知态交互规范；<br>• 平台确认 `ug_agent_session_serv.service` 账户 UID 与 `aiconsole_serv` 优先级机制。 | `11/27` |

### Week 2（11/30 – 12/04）：全栈上机打通单域双快路径、交付路由模型 v1

| 团队 | 本周必达事项 | 截止日 |
| :--- | :--- | :--- |
| **HA-Agent（Owner）** | • 完成 `MasterRouterInput v1.2`（`recentPublicTurns`、`mentions`、脱敏 `attachmentsSummary`、`channel`）接线及诊断打点；<br>• 交付统一评测脚本 `scripts/eval_master_router.py`；<br>• 修复 W1 真机 UClaw 发现的协议差异，联调完成 M2 单域全栈验收；<br>• 协同平台完成首轮端侧并发算力摸底压测。 | `12/04` |
| **算法团队** | • 扩充三语评测集至 `>= 800` 条（补足无标点 ASR、跨轮指代 `C7`、否定/条件对抗 `C6`、纯 HA 干扰词难例）；<br>• 交付 **路由模型 v1**（单域轻量判别 + Stage 2 微调/受限解码），完成首轮全量跑分与 Badcase 聚类分析。 | `12/04` |
| **UClaw 团队** | • 配合验证 `x-country`、`paths`、`attachmentAction: "clear"` 与监控导出文件跨进程可读性；<br>• 配合平台/HA 实测后台长任务与 HA 语音控灯并发时的本地模型排队影响。 | `12/04` |
| **Gateway / 客户端 / QA** | • **`agent-gateway` 于 12/02（周三）交付 M2 测试包上机联调**；<br>• Uliya/语音完成卡片渲染与 `continuation_run_id` `/resume` 开发；<br>• QA 接入 `eval_master_router.py` 并完成 M2 单域与越权 `403` 冒烟。 | `12/02 – 12/04` |

### Week 3（12/07 – 12/11）：打穿跨 Agent 复合/审批/长任务、路由模型 v2 封版

| 团队 | 本周必达事项 | 截止日 |
| :--- | :--- | :--- |
| **HA-Agent（Owner）** | • 落地 `HaDomainSubAgent` 监控片段 `surveillance_clip` `Artifact` 导出生产端；<br>• 集成路由模型 v2 与 Stage 0 轻量语义仲裁；<br>• 跑通真机 M3 全部核心场景（并列复合、串行监控→相册、后台转审批/表单卡片、跨轮续聊、账号重置联动脚本）。 | `12/11` |
| **算法团队** | • 针对 W2 Badcase 专项调优词表、轻量判别与 Stage 2 模型；<br>• **12/10（周四）封版路由模型 v2**：`>= 1,200` 条三语黄金集全量通过 [模块 6 §5](detailed/06-master-router-eval-and-contract.md#5-分层上线门禁指标拒绝单一总准确率) 分层门禁。 | `12/10` |
| **UClaw 团队** | • 联合完成 M3 真机审批（`approve / reject / always_approve`）、多字段 `ask_user`、后台任务取消与跨步入相册验收；<br>• 评审 Phase 2 `A2A-Lite` 与 `SessionMemoryProvider`（`uclaw.sock` + `MEMORY.md`）技术方案。 | `12/11` |
| **Gateway / 客户端 / QA** | • Gateway 修复联调缺陷并封版；<br>• Uliya/语音完成 M3 交互验收提测；<br>• QA 展开 M3 端到端功能回归与语音实录验证。 | `12/11` |

### Week 4（12/14 – 12/18）：压测、故障注入、双形态门禁与 RC 封版

| 团队 | 本周必达事项 | 截止日 |
| :--- | :--- | :--- |
| **HA-Agent（Owner）** | • 主导故障注入验收（进程强杀孤儿恢复、写后断流防重、`sessiond` 停服零双写、核验降级全 `403`）；<br>• 回归 A35 442 条语义/TAPD/CLI 零退化门禁与 A36/A37 分机型配置打包；<br>• 清零 P0/P1 缺陷，**12/18 发布 A36/A37 Phase 1 RC**。 | `12/18` |
| **算法团队** | • 冻结路由模型与配置产物，协助 QA 完成真实 ASR 录音回归；<br>• 确认灰度期 Badcase 自动回收与周度迭代机制。 | `12/17` |
| **UClaw 团队** | • 配合完成并发压测、故障注入与账号重置联动验证；<br>• **12/18 前签字确认 Phase 2 协议与存储并轨契约及下一迭代排期**。 | `12/18` |
| **QA / 运维** | • 完成 M4 压测报告（后台长任务下语音控灯 P95 时延）、双形态（A35 / A36-A37）验收报告与 RC 放行签核。 | `12/18` |

---

## 5. W1 启动会（11/24）必须拍板的 6 项签字清单

为避免开发途中返工，以下 6 项须在 **W1 周二（11/24）启动会** 当场签字定案：

1. **P1 重叠能力细分边界（产品 + HA + 算法 + UClaw）**：确认“影视点播/播控 vs 媒体库海报墙整理”“实时监控检索 vs 跨事件监控总结”的唯一归属与样本口径；
2. **P2 首批开放的跨 Agent 串行组合白名单（产品 + HA + UClaw）**：建议首期严格收敛为 **1～2 个高价值组合**（如“查监控片段 → 存家庭相册”），其余串行需求先走澄清或分步提示；
3. **P1/P3 算法上线门禁与时延预算签字（产品 + 算法 + QA）**：最终确认 [模块 6 §5](detailed/06-master-router-eval-and-contract.md#5-分层上线门禁指标拒绝单一总准确率) 中的各项门槛数值（安全红线 `0%` 不可妥协）；
4. **P4/P5 交互与文案定案（产品 + 客户端）**：纯 HA 句带冲突 `@专家` 的澄清文案、同时挂起上限、后台确认卡及 `Indeterminate` 未知态展示样式；
5. **`agent-session-service` 远端仓与运维归属（基础服务 / 运维 + HA）**：确认 GitLab 仓库地址（如 `ugos-pro/service/agent-session-service`）、`ug_agent_session_serv.service` 维护人及各服务账户 UID；
6. **端侧模型推理优先级策略（平台 + UClaw + HA）**：明确 UClaw 后台长任务与 HA 实时语音控灯共享推理通道时的优先级保障方案。

---

## 6. 五大高危风险与 Owner 止血机制

| 风险项 | 触发后果 | 提前止血动作（Owner 强盯） |
| :--- | :--- | :--- |
| **R1：HA NLU 域边界漏召回 / 误触发导致误转** | HA 指令（如空调/监控口语）被 `ha_nlu_serv` 判为 `OTHER/COMPLEX_QUERY` 而误转 UClaw，或 PDF/相册句误命中 HA 工具。 | 已锁定 **NLU 优先二元路由** 彻底消除 2.5s LLM 路由瓶颈；W1 起聚焦 `ha_nlu_serv` HA 域召回与 `FastPathGuard` 锚点误杀治理，每周三用 `eval_master_router.py` 过堂 Top Badcase；仅对跨轮指代与串行产物按需引入受限解码 Stage 2 模型。 |
| **R2：UClaw 真机线协议与 Mock 存在隐蔽差异** | 等 Gateway 到位后再联调，W3 集中爆雷。 | **W1 周四前 HA 在 `HA100-9395` 绕过 Gateway 直连真 `uclaw_serv.service`**，一次性把 SSE、审批、表单、取消与前缀副作用验透。 |
| **R3：`agent-gateway` 改造滞后阻塞全栈联调** | W2 无法做端到端单域与语音分级测试。 | W1 同步拉齐 Gateway 排期，锁定 **12/02（W2 周三）** 交付 M2 可测包。 |
| **R4：端侧单卡算力争抢拖垮远场语音** | UClaw 后台分析文件时，用户喊“关灯”超时。 | **W2 上机即做首轮并发压测摸底**，不等 W4；发现饥饿立即推动平台/推理网关加实时高优队列。 |
| **R5：跨进程监控片段文件 ACL 不通** | 首批串行场景“监控片段 → 相册”卡在权限拒绝。 | W1 敲定受控导出目录属组与只读权限（支持 `uclaw uid=995` 校验 `x-openid` 后读取），W2 实机验通。 |

---

## 7. 固定协同节奏（4 周运行机制）

- **启动签字会（W1 周二 11/24，60 分钟）**：HA 主导，算法、UClaw、Gateway、客户端、平台、QA 全员到齐，签字关闭第 5 节 6 项待决并认领 W1–W4 交付物。
- **每周三 15:00（30 分钟）— 路由 Badcase & 联调过堂会**：HA + 算法 + UClaw + Gateway，聚焦三件事：① 最新 `eval_master_router.py` 分层跑分与 Top Badcase；② `HA100-9395` 真机阻塞单；③ 下周接口依赖确认。
- **每周五 16:00（30 分钟）— 里程碑 Go/No-Go 实机验收**：以 `HA100-9395` 实机演示 + 自动化评测/回归报告为唯一判据，不达标项直接列入下周 P0 止血单。

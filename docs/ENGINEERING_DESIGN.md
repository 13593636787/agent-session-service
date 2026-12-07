> 版本说明：本文保留 v1 三层架构的历史设计或评测，不代表当前实现。当前单层 memory 以 [DESIGN](../DESIGN.md)、[SPEC](../SPEC.md) 和 [新评测报告](SINGLE_MEMORY_EVALUATION.md) 为准。

# 工程设计补充：事实准入、隔离与实现边界

整体架构入口见 [DESIGN.md](../DESIGN.md)，本页保留独立项目的详细准入和工程约束。

## 范围与实现边界

以 HA `docs/a36-a37/DESIGN.md` 第三节的四层隔离为基础，替换“纯存储服务”的职责定义：本服务拥有事实抽取、结构验证、记忆冲突处理、摘要维护、冷热整理、查询规划和语义筛选。HA、UClaw 接入后无需各自重复实现这些记忆策略。执行计划、可信设备 ID、pending confirmation 和业务授权仍由执行 Agent 负责。

本项目是独立仓库、独立故障边界，不改变 HA 的十 crate workspace，也不生成 NAS systemd unit。Rust 单 package 内按 contract、store、model、lifecycle、recall、api/server 分模块；当前规模不需要把每个职责拆成新 crate。SQLite I/O 由有界 `spawn_blocking` 边界承载；所有网络操作有 deadline。配置/提示词/模型输出与 SQL 均有容量限制。

代码位于独立 `agent-session-service/` 项目根目录。没有取得原 agent-session-service 的源码和旧库 schema，也没有取得“云端开发”会话完整内容；因此这里是在现有 HA 设计文档及此次明确需求基础上实现的新服务，并非已验证兼容的原服务升级。已确认的决策是：记忆跨 thread 复用，原始上下文仍按 thread 隔离；未知旧库不能直接作为新库打开。

依赖复用 HA 已有技术栈：Tokio、Axum/Hyper、serde、rusqlite bundled、chrono/chrono-tz、regex、sha2、tracing。没有引入向量库、远端记忆 SaaS、第二套 HTTP 或时间库。Rust 1.96 构建锁定 Cargo.lock；MIT/Apache 兼容依赖沿用现有栈，SQLite 原生代码通过 rusqlite 引入，本项目 forbid unsafe。发布前应在组织的软件供应链扫描中检查锁文件；未把离线构建等同于安全漏洞审计。

## 归属、证据与事务

```mermaid
flowchart LR
  A[可信 Agent UDS 调用] --> B[SO_PEERCRED + 身份头]
  B --> C[原始消息事务 / 消息级FIFO]
  C --> D[持久异步任务]
  D --> E[Qwen 抽取与笔记维护]
  E --> F[固定 schema / 原文证据 / CAS]
  F --> G[公共类别 + 私有三层 + 4KiB 摘要]
  G --> H[有界召回]
  C --> H
```

owner 由可信 Agent 转发的 OpenID 确定，home 来自相同身份边界。HTTP payload 不能覆盖 owner；agent_id 与监听 socket 绑定且必须通过 UID 白名单。生产 listener 的 UID 不重叠。公共数据也带 owner，不能用同 home 作为跨用户读取权限。原始对话严格 thread 隔离，长期记忆则按用户已确认的要求跨 thread 复用。

消息使用客户端稳定 message_id、turn_id、连续 ordinal，实现精确重试；同 key 不同内容返回冲突。user 开始，assistant final 结束，中间可有多次澄清问答和执行过程。完成消息、轮次状态与后台任务在同一事务提交，因此重启不会漏掉维护。只有配置为 `public_writer=true` 的 Agent 的 user/assistant 对话同时投影到公共表，tool只保存为私有执行轨迹。每次 model call 使用服务端构造的 scoped snapshot，模型不能选择 owner、home、Agent 或 SQL。

## 公共记忆

仅六类，类别 JSON 的键固定：

| 类别 | 值 |
|---|---|
| device_aliases | `[{"alias":"宝宝房","map":"次卧"}]` |
| clarification_defaults | `[{"command":"打开卧室灯光","clarify":"一楼"}]` |
| media_preferences | `[{"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]}]` |
| volume_preference | `[{"defaultVolumeCap":"40"}]` |
| locale_preference | `[{"locale":"zh-Hans"}]`，支持 en/de |
| reply_preferences | `[{"text":"以后回复简洁明了"}]` |

维护载入 owner/home 下已有公共条目，Qwen 返回条目级 `insert/update/delete` 操作（兼容旧 `upsert`），确定性代码检查类别、条目 id、字段、类型、显式声明规则、领域词和实体字面来源；程序按 id 原子增量提交。临时指令、假设、引用或无证据输出不能直接变成公共偏好。规则位于启动时编译验证的 `config/memory_policy.toml`。

如果模型仅换写了中文/ASCII 的句号、逗号、分号、冒号、问号或感叹号，服务可按逐字符等价关系找回原文实际片段，再进行上述校验并保存原文。该恢复不会改动文字、空格、顺序、数字或否定；无法重新匹配来源的 evidence 仍拒绝，原始单次模型评测仍按严格预期判分。

每个 proposal 只影响一条公共记忆。新增使用 insert 和空 id，修改使用 update，删除使用 delete；update 缺省 id 时只按唯一业务键补全，不能唯一定位的目标不会猜测。未出现的条目不会被隐式删除。媒体、音量、语种和通用偏好使用单条对象；每一类别 revision 做 CAS，任何 ID、证据或 CAS 错误都不会留下半次写入。

实体出现不等于允许任意改写它的含义。准入还依据完整原话中的对应子句校验媒体喜恶极性、别名目标/语种/音量的否定关系；音量必须命中完整数字，不能从 `140` 截出 `40`。删除不仅需要遗忘意图，还须匹配被删除类别的对象：删除音量偏好不能顺带删除语种偏好，`不要忘记` 不能当作遗忘命令。校验不通过的提案不会写入；复杂表述的支持程度由回归用例和真实模型评测约束，不能据此宣称任意自然语言均已覆盖。

这些记录不直接产生 executable、可信设备 ID 或授权。设备别名仍需要 HA 实时目录 grounding；defaultVolumeCap 是偏好而非授权上限，当次明确指令与执行规则由调用 Agent 决定。

## 公共上下文笔记

每个owner/home/thread维护一份公共笔记。按[MESSAGE_NOTE_FLOWS.md](MESSAGE_NOTE_FLOWS.md)，在维护新轮次前检查旧笔记是否超过4096字节；超限先用note_compress压缩为纯文本，程序加固定标题，然后只对当前轮次调用note_refine。精炼返回has_value/refined_dialogue，程序UTF-8安全截断到200字节（含...）后直接追加，持久上限4297字节。模型不得把建议变成既成事实，实体、否定、更正保真需要真实语义评测。

## 私有分层记忆

profile最多5条/4096字节，active最多2048字节，outdated最多10240字节；三层合计最多256条。SQLite是权威存储，active_text仅为同一数据的投影。完整流程、统计定义和失败边界见[MEMORY_LIFECYCLE.md](MEMORY_LIFECYCLE.md)。

私有 extract 输入当前非 tool 对话及全部 profile/active，直接完成去重、冲突更新与精炼；明确遗忘时补充 outdated。输出 operation/target_ids/text/evidence，正文与原文证据分开保存。事实审核只接受或拒绝提案，不构成第二个冲突规划器；无效变更原子拒绝。新增事实先进入 active；Dream 通过稳定性分类、受控 ID 选择与独立审核维护 profile，不依赖固定画像字段。Dream 整理已存非画像条目的同层/跨层冲突与合并，并结合近期对话提升相关冷记忆。详细输入、边界和参考依据见 [提示词与提取改造](PROMPT_AND_EXTRACTION_REDESIGN.md)。

冷热调度与冲突清理解耦。程序按衰减使用分执行超限升降层：access_count初始1、真实选中召回才+1，score=access_count×exp(-0.1×完整24小时数)。冷旧值删除需受控ID和独立复核；存在额外未覆盖字段时不删除整条。完整流程见MEMORY_LIFECYCLE.md。

显式私有遗忘使用同一 extract 的 delete 操作，目标须在输入快照内且经事实审核。代码删除整条更正/合并来源链；无匹配为 no-op。遗忘不等于删除原始对话，线程删除或管理擦除才清除对应原始记录。

提交使用revision/generation/lease校验，合并并发实际召回统计；已被删除、清空屏障前的后台工作不得重新创建事实。模型语义审核不保证绝对正确，固定质量测试与真实模型评测不可省略。

## 召回与延迟

公共 context、private recent、public memory 都走确定性 SQL/关键词匹配，不调用模型。公共记忆按别名/默认命令相关词命中；媒体操作触发媒体/音量类别；语种/回复风格始终装载。

private context search 读取最近三轮受限片段，Qwen 只输出 date_term/keywords。日期必须是 query 原词且由本地时区解析，拒绝模型扩大范围；关键词是最多八个字面字符串，SQL 参数化并进行 Unicode 小写化后字面匹配，不执行 regex/glob 命令。历史结果带真实时间。无需检索时两个数组为空，不扫描全库。

private memory对无信息输入直接返回空，其余加载memory，模型从BM25F top20和usage top10组成的候选集最多选5条。模型等待和私有请求总预算均使用`recall.timeout_ms`，默认2000ms且配置值严格生效；失败在完整memory集合做BM25/时间频次0.7/0.3混合回退，明确标记degraded。

模型 transport 区分 foreground/background 并发预算，后台不会占满客户端前台信号量，但无法强制端侧推理引擎抢占已经运行的生成。需分别报告空闲、混合负载的 p50/p95、正确率及 degraded 比例。此次不引入会增加删除失效风险的语义缓存；SQL scope 索引和轻量 prompt 是主要降时延手段。

默认2000ms同时约束模型等待和私有请求总预算，2s仍是接口优化目标，不是已测得的生产 SLA。开发机经 SSH 代理到 NAS 的测量包含代理/网络耗时；同机 UDS 部署不能直接照搬该耗时，也不能把超时降级响应计作模型正确召回。完整接入、生产并发与长上下文压力测试仍须在实际部署组合上完成。

## 对原始十六项需求的覆盖

| 需求 | 实现位置 |
|---|---|
| 1–4 独立服务、UDS、隔离、公共/私有表 | api/server、config、store/schema.sql |
| 5 公共4KiB异步笔记 | lifecycle summarize、summary job/CAS |
| 6 私有原始上下文 | private_messages 与完整 turns |
| 7–8 公私记忆、六类别固定结构与冲突 | shared、lifecycle、shared_memories |
| 9 私有三层、冷热/LRU、分阶段维护 | lifecycle、private_memories、private_sources |
| 10 公共窗口+近两轮 | context/public |
| 11 私有日期/关键词历史检索 | context/private/search、dates |
| 12 私有可配置最近轮数（默认两轮） | context/private/recent |
| 13 公共分类召回 | memory/public/recall |
| 14 profile+最多五条私有语义召回 | memory/private/recall |
| 15 角色消息与完整轮次异步维护 | messages、jobs、maintenance |
| 16 功能/模型质量/延迟测试 | tests、evaluation、scripts/evaluate_live.py |

质量与延迟结论以实际评测产物为准。当前未做旧库迁移、HA/UClaw Provider 改造或生产 NAS 部署，也未宣称未经实测的并发性能和全语言语义覆盖。


分层维护、显式遗忘、召回统计与两阶段笔记合同见 [MEMORY_LIFECYCLE.md](MEMORY_LIFECYCLE.md)：独立profile/active/冷热调度，代码控制容量；维护新轮次前检查旧笔记是否超限，先压缩并审核，再精炼当前轮次并追加。旧的整库dream与keep_ids摘要协议已删除。

私有上下文检索：有检索主题但 `date_term=[]` 时，仅检索 `recall.timezone` 的当天（当地零点至次日零点，左闭右开）；不再跨所有历史日期。仅含今天日期可省略，明确的非当天日期不可丢失。两个数组均空表示无需检索。询问今天全部对话而无关键词时保留 `date_term:["今天"]` 以避免与无需检索混淆。整轮返回可能包含跨午夜的相邻消息，范围约束作用于命中的消息。

## Schema 9 维护可靠性

删除 thread 保留所有公共/私有记忆及统计。记忆任务按 owner/home/agent 分区串行、跨分区公平并行；独立 summary worker 维护笔记。正常任务最多尝试3次，耗尽进入 dead，排空后补偿一次，再失败进入 review 并发布持久通知。人工重试、丢弃或手动维护只能经独立 admin UDS。具体状态机、容量、画像准入和升级约束见 [MAINTENANCE_RELIABILITY.md](MAINTENANCE_RELIABILITY.md)。

# 会话与记忆全生命周期架构

本设计描述单层 memory 架构（SQLite schema 10）。私有记忆维护只有 extract 与 autoDream 两个模型角色，取消 profile/active/outdated 及其独立 verifier。公共记忆六类规则、上下文与日常笔记合同继续保留。

## 1. 服务与隔离

服务使用 Rust、SQLite WAL、HTTP/1.1 over Unix Domain Socket，守护进程为 `ug-agent-sessiond`。每个 socket 绑定 agent_id，内核 peer UID 白名单验证调用者；可信身份头形成 owner/home。JSON 不能替代可信身份或跨 agent 读取。

| 数据 | 主作用域 | 跨 thread |
| --- | --- | --- |
| 公共原始对话、日常笔记 | owner/home/thread | 否 |
| 私有原始对话 | owner/home/thread/agent | 否 |
| 公共六类记忆 | owner/home/category | 是 |
| 私有 memory | owner/home/agent/id | 是 |
| Dream 游标与记忆 revision | owner/home/agent | 是 |

只有 `master-agent` 的消息进入公共上下文并参与公共记忆 extract。其他 agent 只维护自己的私有 memory。删除 thread 仅删除该 thread 的上下文与任务，不删除跨会话记忆；来源 thread/turn 字段只是出处。

## 2. 整体结构

```mermaid
flowchart TB
    Client[可信 Agent / HTTP over UDS] --> API[身份校验与消息合同]
    API --> DB[(SQLite 原始消息 / 完整轮次)]
    DB --> Queue[持久分区队列 owner + home + agent]
    Queue --> Worker[有界 Worker 池 / 分区串行]
    Worker --> Route{agent_id}
    Route -->|master-agent| Public[公共 extract：已有六类记忆 + 新消息]
    Public --> PC[类别与证据准入 / CAS]
    PC --> Shared[(结构化公共记忆)]
    Route -->|其他 agent| Extract[私有 extract：全部 memory + 新消息]
    Extract --> Admission[ID / 证据 / 长度校验]
    Admission --> Commit[独立事务提交 / 用户消息标记]
    Commit --> Memory[(memory：每分区最多 200 条)]
    Commit -->|完整轮 final| DreamQueue[合并待处理 Dream 任务]
    DB -->|游标后公共及本 agent 原话| Dream[autoDream：冲突删除 / 重复与相近合并]
    DreamQueue --> Dream
    Memory --> Dream
    Dream --> DC[源 ID 校验 / 继承最高分来源统计 / CAS]
    DC --> Memory
    DC --> Cursor[事务更新对话游标]
    DB -->|master-agent 完整轮| Notes[异步笔记：先按需压缩 / 再精炼追加]
    Memory --> Candidates[BM25 top20 + score 补充10条 / 去重]
    Candidates --> Select[LLM 选最多5条]
    Select -->|失败或超过2秒| Fallback[0.7 norm BM25 + 0.3 norm score]
    Select --> Access[复核版本 / 更新命中条目统计]
    Fallback --> Access
    Access --> Client
    Shared -->|确定性类别匹配| Client
```

## 3. 上下文写入

`POST /v1/messages` 接受 role=`user/assistant/tool`。turn_id 和 ordinal 由客户端提供；ordinal 是该轮消息序号，服务验证连续、幂等和顺序，不能由多个写入者独立猜测。客户端应串行化同轮写入。助手的 `final_message=true` 结束完整轮次；澄清和工具消息都保留在这一轮中。

消息、轮次状态和维护事件同事务写入。user 消息立即排入 memory 事件；非 final assistant 不提取；final assistant 读取完整轮次。若该轮 user 已有成功提取标记，则跳过 extract，否则以完整轮次兜底。只有实际维护成功才设置标记，失败不会提前标记。工具内容落原始上下文，不作为可直接信任的用户偏好来源。

## 4. 上下文维护

公共笔记仍使用两个独立角色：

1. 维护前检查已有笔记；若超过 4096 UTF-8 字节，调用 `note_compress`。
2. 压缩后由程序组织 `##已经总结过的对话摘要:` 和 `##已经进行的对话精炼:` 两节。
3. `note_refine` 只处理当前完整轮次，过滤执行命令、寒暄、情绪及没有新实体价值的信息。
4. 精炼超过 200 字节时按 UTF-8 边界截断并带 `...`；程序追加精炼结果。
5. 末轮追加可能使存储达到 4297 字节；下一次维护前压缩。公共读取窗口仍有界。笔记 CAS 和 through_seq 防止重试重复追加。

私有上下文直接存原始 user/assistant/tool 消息，不写公共笔记。详见 [上下文与笔记](docs/CONTEXT_AND_NOTES.md)。

## 5. 上下文召回

- 公共接口按 owner/home/thread 返回有界笔记和最近两完整轮。
- 私有 recent 接口默认两轮，可传 `turn_count`。
- 私有 search 先读最近上下文，再让 `search_plan` 输出 `date_term` 与 `keywords`。必要查询且 date_term 为空表示今天；问候、操作命令等不应触发检索。
- 时间解释器在配置时区内解析“昨天”“上周”“上月5号”等，SQL 进行字面关键词与时间区间检索，禁止把模型输出作为 SQL 或 shell。
- 命中消息扩展为完整轮，最后按时间排列；默认最多 10 轮、content 累计 4096 字节，先达到的限制生效，不截半轮。不支持的日期或模型失败不会放宽为全库搜索。

## 6. 公共记忆写入与维护

链路保持为：当前未提取消息 + 已有六类公共记忆 → `extract_public_memory` → 类别、明确意图、证据和值校验 → 对类别进行新增、修改、删除 → CAS 提交。

六类固定为 `device_aliases`、`clarification_defaults`、`media_preferences`、`volume_preference`、`locale_preference`、`reply_preferences`。不是六类内的内容不会转写到 master-agent 私有记忆。公共记忆为 HA grounding 提供别名与澄清默认等上下文，不授予执行权限。

## 7. 私有记忆写入：extract

每个 owner/home/agent 只有一个 memory 集合，最多 200 条。新建或更新的单条正文最多 512 UTF-8 字节；不再有总量 2KB 的 active 限制。旧库迁移的较长条目保留原文，不静默截断。

### 7.1 输入与模型决策

从 SQL 读取全部 memory 正文与更新时间，每条使用本次快照的 `c0...c199` 临时标签。加载当前消息，提供明确容量和证据边界，调用一次 `extract_private_memory`。

模型同时负责提炼和与已有记忆比较：

- 新事实新增；同义重复不写。
- 同一主体同一事实发生改变时更新对应条目，保留未被改变的独立条件。
- 不同主体、不同时间事件可以并存，不能仅因关键词相同覆盖。
- 明确遗忘删除对应条目。
- 正文精炼为自包含事实，证据逐字引用当前消息；模型用省略号引用时，仅在同一消息能唯一恢复长度合规的连续原文后恢复；默认保留陈述语言和专有名称。

### 7.2 程序准入与提交

程序验证固定 schema、快照内 ID、每 ID 最多修改一次、单条正文长度、证据来源、凭据过滤和删除用户证据。最多 16 个操作，每操作最多 8 个源 ID。模型不决定 owner、真实 ID、revision 或访问统计。

普通成功路径只有一次 extract 模型调用。JSON 语法恢复和一次有界格式纠错仍保留；schema/evidence 提案错误可由同一 extract 纠正一次。这是错误恢复，不是额外 verifier。

更新单条保留 ID 与访问统计；合并多条继承最高 score 来源的整组统计。新条目 access_count=1、最近访问时间=当前时间。完全重复不刷新统计。超过 200 条按确定性 score 淘汰最低分。最终原子提交 memory、revision 和 user 提取标记。

## 8. 私有记忆整理：autoDream

### 8.1 调度与背景

私有 agent 的 final assistant memory 事件成功结束后，入队独立 `dream` 任务，即使 final 因 user 标记跳过 extract 也会触发。每分区合并待执行 Dream；新提取事件优先。Dream 与 extract 共享分区互斥，其他分区可并行。

Dream 读取 owner/home/agent 的持久游标之后至本次边界的原始公共对话，以及当前 agent 私有对话。只读 user/assistant，不读取其他 agent 私有消息，也不用笔记替代原话。每页最多 64 条、32KiB，固定上界分页；新完成轮次可要求待执行任务继续覆盖新增对话。

### 8.2 一个模型提案

加载全部 memory 和本页原话，调用一次 `dream_consolidate`。模型只提出两种操作：

- `merges`：合并重复、冗余或同事项的互补条目，保留主体、时间、否定、数值和条件。
- `deletes`：删除冲突失效或用户明确撤回条目，提供本页用户 seq 或保留的 replacement_id。

Dream 不从背景重新新增已经遗忘的事实，不产生 profile，也没有升层、降层和后置 verifier。程序验证源 ID、删除证据 seq、替代项必须存活、操作不能重叠、合并必须更简洁。仅有合法seq不构成删除依据：同一轮刚更新的事实不能再仅据该轮原话删除，且证据或替代项须有词面关联；不满足前置条件的删除建议作为no-op，其他合法整理仍可提交。该条件不能证明所有语义关系正确。

### 8.3 合并统计与事务

设各源分数为 `score=access_count×exp(-0.1×days_since_last_access)`。选最高分的**同一源条目**，完整复制 access_count、last_accessed_at_ms、last_recalled_at_ms、recall_count。禁止“次数取 A 的最大值、时间取 B 的最大值”。合并本身不增加访问次数、不把年龄归零；创建时间也保留选中源值（旧未访问条目用它作为评分基准），更新时间取源最新。

一次事务提交新 memory、revision 和本页游标。失败不推进游标；extract 已经独立提交，不被回滚。前台实际召回修改 revision，后台旧快照提交会冲突并重新读取，避免覆盖最新访问统计。分页重试从最后成功游标继续。

## 9. 记忆召回

### 9.1 公共记忆

无需 LLM。别名和澄清默认按 query 命中；媒体动作词命中时加载影视偏好和音量；语言与回复偏好直接加载。按类别返回已有记录。

### 9.2 私有记忆

1. 校验作用域与 query；明显不需召回的输入短路。
2. 读取全部最多 200 条 memory。
3. BM25 选最多 20 个正分条目；再从未入选条目中按时间/次数 score 补充最多 10 条，去重后最多 30 条。
4. 将候选全文、当前 query、最近三轮有界上下文交给 `select_memory`，选最相关的最多 5 条，可返回空集合。
5. 模型最多等待 2s；超时、错误或非法 ID 时，在全 200 条中以 `0.7×norm(BM25)+0.3×norm(score)` 回退。norm 为相关候选中的最大值归一化；score 在 log 域计算以防数值下溢。无区分度的共有词不能独自形成命中。
6. 复查当前 revision，若有变化则按最新状态重新检索；实际返回命中才增加 access_count/recall_count 并更新时间。读取候选和 Dream 整理不计召回。

BM25 使用中文双字词和拉丁字母/数字词，k1=1.2、b=0.75。高频 score 补充保证无词面重合但常用的记忆仍有机会参与语义选择；也会引入无关候选，必须允许模型返回空集合。

私有召回默认模型预算不超过 2000ms，总内部预算 2100ms（含装配和访问写回），并非硬保证总请求 2s。响应区分 `degraded`、`reason`、`access_recorded`，不把超时降级说成模型正常命中。

## 10. 存储、恢复与交付边界

模型调用不占 SQLite 事务。更新采用 revision CAS、任务 lease、attempt 与 owner generation 检查。正常失败有界重试，达到上限进入 dead，随后恢复一次，仍失败进入人工维护通知；不会无限阻塞所有用户。

schema 10 自动迁移旧三层有效条目，去掉已被 superseded 的旧副本并保留使用统计。迁移后超 200 按相同评分保留前 200，因此升级前应备份数据库及 WAL 并在副本上验证。原始对话与公共记忆不受三层取消影响。API 私有状态改为 `memory`，旧三层字段删除，调用方需同步升级。

有界程序校验保证结构、隔离和原子性，无法证明所有自然语言推理正确。语义遗漏、合并丢约束和低词面召回需持续用冻结评测与新领域留出集测量。实际评测命令见 [测试说明](docs/TESTING.md)，当前结果与限制见 [评测报告](docs/SINGLE_MEMORY_EVALUATION.md)。

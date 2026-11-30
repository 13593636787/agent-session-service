# 存储、任务与删除合同

本文描述当前 `src/schema.sql` 与 `src/store/` 的实际行为。数据库是会话与记忆的唯一事实来源；模型只提交候选变更，不能直接执行 SQL。当前实现是一个独立的新服务，没有保留旧 storage-only API，也没有针对尚未取得的旧服务数据库提供迁移程序。

## 隔离键与表职责

所有表都保留 `owner_id` 和 `home_id`。同一家庭中的不同用户仍然隔离；“公共”仅表示同一用户、同一家庭中多个 Agent 可读。

| 数据 | 隔离键 | SQL 表 | 说明 |
| --- | --- | --- | --- |
| 完整轮次 | owner + home + thread + agent + turn | `turns` | 保存起始时间、完成时间、下一条 ordinal、维护完成标记 |
| Agent 原始对话 | owner + home + thread + agent | `private_messages` | 所有 Agent 写入；包括 user/assistant/tool、中间澄清与最终回复 |
| 公共对话 | owner + home + thread | `public_messages` | 仅 `master-agent` 的消息投影；随对应原始消息级联删除 |
| 公共摘要 | owner + home + thread | `summaries` | 4297 UTF-8 字节以内的文本（4096为下次维护前压缩阈值）、结构化document_json、处理游标、revision |
| 公共记忆 | owner + home + category | `shared_memories` | 六个固定类别；每类别保存完整结构化 JSON 与 revision |
| 私有记忆 | owner + home + agent + memory id | `private_memories` | profile / active / outdated 三层，跨 thread 复用 |
| 私有版本与抽取屏障 | owner + home + agent | `private_state` | revision、分阶段维护 计数、清空屏障 |
| 用户世代与公共抽取屏障 | owner + home | `owner_state` | generation 与 shared_barrier；阻止过期后台任务复活数据 |
| 公共/私有来源 | owner + home + category/agent + source thread | `shared_sources` / `private_sources` | 删除来源 thread 时清理衍生记忆 |
| 后台任务 | owner + home + thread + agent + turn + kind + message_seq | `jobs` | memory / summary；持久租约、重试、错误分类 |

维护算法详见[MEMORY_LIFECYCLE.md](MEMORY_LIFECYCLE.md)：profile、active和冷热调度分别执行，公共笔记分精炼与超限压缩两阶段；旧dream/keep_ids协议已移除。

## 消息写入和完整轮次

首条必须为 `ordinal=0` 的 user 消息。后续 ordinal 连续递增，同轮最多 64 条；只有 assistant 能设置 `final_message=true`。最终消息成功提交后该轮关闭，不能再追加。一个轮次可以包含多次澄清问答，不要求只有一条 user 和一条 assistant。

消息幂等键受当前 owner/home/thread/agent 限制，同时约束 `message_id` 和 `(turn_id, ordinal)`。完全相同的重放返回已有序号及 `duplicate=true`；复用同一键却修改正文、角色、完成标记或其他字段返回 `idempotency_conflict`，不会覆盖旧数据。

每条user/assistant与memory事件入队处于同一事务；tool只落盘。master-agent的最终assistant额外入队summary事件。队列已满时当前消息及轮次状态一起回滚，可以释放压力后重试相同消息。接口返回消息写入成功只代表持久化和入队成功，不代表模型维护已经完成。

最近对话接口默认返回两个**完整轮次**（private/recent支持turn_count），包含该轮所有澄清消息，按轮次起始顺序排列；正在进行的轮次不会混入最近完整轮次。正文时间由服务端生成，接口不接收调用方回填的时间戳。

## SQLite 与并发

数据库使用 WAL、`synchronous=NORMAL`、`foreign_keys=ON` 和 `busy_timeout=1000ms`。当前实现使用单个 SQLite 连接和互斥锁，不是独立读连接池。所有 SQL 在有界 `spawn_blocking` 边界执行；最多允许 32 个在途存储操作，等待容量最多 200ms，超出返回 `capacity_exceeded`。

事务负责消息/公共投影/任务、记忆变更/来源/任务完成、摘要文本/游标/revision 的原子性。SQL 使用参数绑定；动态构造的仅为代码固定的列名、表名及关键词占位符。搜索不执行 shell、glob、正则或用户提供的 SQL。

原始检索先限制 owner/home/thread/agent，再做日期和关键词过滤。日期范围为 `[since, until)`；多个关键词为 OR，关键词和日期为 AND。文本和关键词使用 Rust Unicode 小写规范化后做字面子串匹配，`%`、`_`、`[` 等字符没有通配符意义。

## 后台任务、顺序与恢复

正常任务状态为 `pending -> running -> done`，失败有界退避；最多3次尝试后进入 `dead.pending`。分区正常任务排空且没有可调度正常任务时补偿一次，再失败为 `dead.review`，同事务写入持久通知。dead 不阻塞新正常任务；普通 Agent 不能绕过 review。人工通过独立 admin socket 重试、丢弃或手动维护。

`maintenance_queues` 按 owner/home/agent/kind/thread_key 持久化；memory 的 thread_key 为空，summary 按 thread 分区。同一记忆分区跨 thread 串行，不同分区公平轮转。默认2个 memory worker，可配置1–4，另有独立 summary worker。last_completed_seq 防止旧 dead 补偿覆盖后来成功的消息。claim、lease、generation 和提交均受事务保护；租约到期进入相同失败处理，不无限重试。详见 [维护可靠性](MAINTENANCE_RELIABILITY.md)。

队列持久化，内存通知仅降低唤醒延迟；停机统一取消并等待 worker 退出。状态接口仍按当前 thread/Agent 返回有界诊断，不泄漏其他分区原话。

## CAS 与过期写入

公共类别更新携带 `expected_revision`；私有快照和公共摘要携带读取时的 revision。服务在事务内检查当前版本，成功后加一。任一类别发生冲突，整次维护事务回滚，包含同批其他类别、私有记忆和任务完成标记。

此外，提交必须匹配任务 id、owner/home/thread/agent、turn、kind、generation、attempt 和有效租约。以下情况都不能提交旧输出：任务被删除、被清空撤销、租约过期后重新领取，或者 owner generation 已改变。

实际私有记忆召回通过 `touch` 更新命中条目的 `last_accessed_at_ms` 和 usage_json.recall_count；未被更正的 outdated 命中后原子升为active，并记录 last_promoted_at_ms。后台提交私有快照时合并同 id 的最新访问时间与召回次数，避免慢模型输出覆盖并发发生的真实访问。过时条目有 `superseded_by` 时必须继续留在 outdated 层，不允许通过维护提交恢复为 active/profile。


此规则优先避免误删已有事实，不保证自动解决所有隐含冲突。用户只说“我在上海工作”，没有明确更正旧职业地点时，新旧事实可能同时保留；调用方不应把这类共存解释为已经完成冲突消解。公共记忆仍采用各固定类别的键与合并规则，例如同一 alias 的新 map 替换旧值，不受私有 `target_ids` 提案规则影响。


明确的私有记忆遗忘按 `superseded_by` 的双向连通分量清理：删除合并项会同时删除其冷来源，删除旧来源也会删除包含该事实的合并结果及后续更正。关联项的 text 和 evidence 一并移除，避免保留衍生副本。无关记忆保留；这个保守范围可能连带删除同一合并项中的其他事实。遗忘记忆不删除原始对话，需要删除原始对话时使用 thread 删除接口。

公共记忆检查本轮全部用户消息，私有记忆检查本轮全部用户与助手消息；其中任一消息命中凭据词时，跳过对应记忆写入。检查不只覆盖模型选出的 evidence，防止模型通过截取密码值或助理复述的片段绕过过滤。

## 固定容量

容量以 UTF-8 字节计量，不是字符数或 token 数。以下为当前代码上限；公开配置中的模型预算和召回限制见 API 与配置文档。

| 对象 | 上限 |
| --- | --- |
| 单条消息正文 | 16 KiB |
| 单个完整/进行中轮次正文总量 | 64 KiB、64 条消息 |
| 原始私有消息总数 | 100,000 条 |
| 公共摘要文本 | 4297 字节（旧文本>4096时下轮先压缩） |
| 单个公共记忆类别 JSON | 16 KiB |
| 公共列表类别 | 每类别最多 64 条；字段文本另有 schema 上限 |
| 私有 active 文本 | 2048 字节，按每条 text 字节数加一个分隔字节计算 |
| 私有 profile | 5 条，文本总窗口 4096 字节 |
| 私有 outdated 文本 | 10 KiB |
| 单个私有快照 | 最多 256 条；单条 evidence 16 KiB，全部 evidence 合计 64 KiB |
| 未完成或 dead 任务 | 每分区128个，全局1024个 |
| done/canceled 任务保留 | 最近 2048 个；终态裁剪不删除原始轮次完成标记 |
| owner/home 分区 | 10,000 个 |
| owner/home/agent 私有分区 | 20,000 个 |

不存在自动按时间删除原始对话的 TTL。容量不足时明确拒绝新写入，由调用方执行用户授权的清理；服务不会静默丢弃历史以制造写入成功。WAL 可以复用，逻辑删除也不会自动缩小主数据库文件。当前服务未提供在线备份、VACUUM 调度或物理介质安全擦除保证。

## 清空、删除和注销

这三个操作范围不同：

| 操作 | 删除范围 | 保留范围 |
| --- | --- | --- |
| 清空 public memory | 当前 owner/home 的所有共享类别及来源；撤销其旧 memory 任务 | 原始对话、公共摘要、各 Agent 私有记忆 |
| 清空 private memory | 当前 owner/home/调用 Agent 的三层私有记忆及来源；撤销其旧 memory 任务 | 原始对话、公共摘要、共享记忆、其他 Agent 私有记忆 |
| 删除 thread | 当前 owner/home/thread 下所有 Agent 原始轮次/消息/任务、公共投影和摘要，不删除长期记忆 | 全部公共/私有记忆、revision和访问统计；其他 thread 的原始对话 |
| admin purge | 当前 owner/home 下所有 Agent 会话、摘要、记忆、来源、任务、私有状态 | `owner_state` 的新 generation/屏障墓碑，以及其他 owner/home 数据 |


清空屏障以消息序号定义。清空前已经开始、但尚未收到最终回复的轮次，之后完成也不会触发旧内容抽取。新轮次可以重新产生记忆；维护快照不会把屏障之前的最近对话和摘要送回抽取模型。删除与清空同时推进 generation；其他仍有效的任务从新快照重新执行。

## 数据文件与升级

- 服务启动要求数据库父目录属于当前服务账号且权限为 `0700`；数据库及 WAL 为 `0600`。UDS 权限和 UID 白名单属于独立访问边界。
- 新库设置 `application_id=1095978290`、`user_version=8`。非空且 version=0 的数据库以 `legacy_database_requires_migration` 拒绝；其他应用标识以 `foreign_database` 拒绝；更高版本以 `unsupported_database_version` 拒绝。
- 不允许把旧 `agent-session-service` 或 HA 数据库路径直接作为新库路径来“原位升级”。先停止旧写者，保留一致性备份，再依据实际旧 schema 编写并验证离线转换，检查身份映射、消息序号、来源、revision、删除语义和数量，最后切换调用方。
- 运行库、WAL、模型输入输出和测试报告放在忽略目录，不能提交仓库。数据库的逻辑删除不替代备份保留策略或介质层删除。


schema 1→2 事务重建 private_messages 的 role CHECK 以接纳 tool，保留seq和公共投影引用；schema 2→3 增加 private_memories.usage_json，默认计数0。新库直接为9。原本 storage-only 的未知数据库仍拒绝自动迁移。迁移回归验证旧公共消息和外键未丢失。

历史 schema 3 曾按固定五字段规范画像；现行迁移不再使用该白名单，仅执行确定性结构/容量约束，画像语义由后续 Dream 审查；统计字段与版本一起提交。实际private条目更正须在精炼文本中保留未受影响的事实，旧条目通过superseded_by关联新条目，遗忘仍遍历整条来源链。

历史 Schema 3→4 在事务内把每个 owner/home/agent 的 active 窗口收缩到 2048 字节：沿用实际访问时间 LRU，将溢出条目降为 outdated 并记录 cold_since_ms；冷层仍按既有10KiB/7天压力淘汰规则维护。保留正文、来源和访问统计，不重新分类 profile。revision 与版本原子更新，重复打开不会再次迁移。公共摘要和 profile 的4096字节上限不变。

## Schema 4→5：结构化公共笔记

事务内增加summaries.document_json，默认空对象，版本更新至5。旧文本在第一次维护时惰性导入摘要区，不重写旧正文；新笔记保存版本、摘要/精炼区、消息序号范围、anchors、压缩次数、舍弃总数和最近32项舍弃来源范围。text与document的渲染必须一致，和through_seq/revision一同原子提交。无法验证的新文档拒绝，数据库重启保持内容不变。

usage_json新增字段有serde默认值，旧行无需回填：context_hits、last_context_hit_at_ms、last_recalled_at_ms、promotion_count、demotion_count。保留recall_count、cold_since_ms和last_promoted_at_ms。后台维护合并并发召回计数/时间；若拟删除条目在快照后被召回，则以revision_conflict拒绝提交，重新评估容量，避免删除刚使用的事实。

来源 thread 只用于溯源；删除会话仅删除其上下文、摘要与关联任务，不删除公共类别或私有快照，不改变记忆 revision/访问统计。提升 owner generation 使旧在途快照失效；存活任务重新读取，已完成记忆不回滚。

## Schema 5→6：消息FIFO和笔记阈值

详见[MESSAGE_NOTE_FLOWS.md](MESSAGE_NOTE_FLOWS.md)。private_messages增加memory_extracted及memory_extracted_at_ms；jobs增加message_seq和对应唯一键，按消息序号执行；summary CHECK改为4297。旧完整轮任务保留，未完成轮恢复消息事件，迁移超过队列容量时整体回滚。标记和成功记忆变更同一事务提交，turn.memory_done仅表示最终事件已消费。

## Schema 6→7

原子迁移master_agent到master-agent：turns、private_messages、jobs、private_state、private_memories、private_sources；延迟外键检查，主键冲突则整个迁移失败。调用方Socket配置需同步更新，旧身份不再被接受。历史私有快照保留，不自动转换为公共类别。

usage_json新增access_count，迁移值为1+recall_count；新记忆默认1。旧schema迁移容量归一化使用当前确定性评分，历史LRU/七天优先级不再是运行时合同。正常落库和实际访问都在事务中维护统计；后台提交以原快照为基准叠加并发真实访问增量，拟删除已被召回项须重读后重试。

共享记忆的clear barrier只影响master队列；私有barrier只影响本agent，不得因清空公共记忆丢弃其他agent的待维护消息。owner删除/撤销代际仍会使已领取旧快照失效。


## Schema 8：Dream 公共对话游标

`private_state.dream_cursor` 默认0，按 owner/home/agent 隔离并跨 thread 共享。
`jobs.dream_through_seq` 是首次领取时的公共消息上界，`jobs.extraction_done` 标记同任务是否已提交第一批提取。
`public_dream(owner_id,home_id,seq)` 支持有界增量扫描。
迁移7→8在事务内新增字段与索引，保留现有消息、记忆、访问次数与任务；重复打开不会再次迁移。
迁移后各 agent 从当前保留的公共历史开始推进，不把旧笔记当作已处理对话的证明。

每页最多64条、32768正文bytes；单条消息不截断。记忆/计数/游标/任务状态原子提交，CAS检查旧游标、固定上界、lease和generation。
还有后续页时重排同任务，保留固定上界、设置extraction_done，已提交进度后重置重试次数。
相关性失败不移动游标；清空私有记忆推进游标至清空屏障。细节见 [Dream 游标合同](DREAM_CURSOR.md)。

## Schema 9

新增 maintenance_queues、dead_jobs、maintenance_notifications，保留既有记忆与访问统计并迁移已有任务。旧 dead 进入一次补偿；历史 profile 不在 SQL 升级中按正则重新分类，由后续 Dream 审查。升级前停写备份；新库不能用旧二进制直接回滚。

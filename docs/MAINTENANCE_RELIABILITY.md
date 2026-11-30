# 跨会话记忆、分区维护与人工接管

## 数据归属和删除边界

公共记忆由 owner/home 拥有，由 master-agent 写入；私有记忆由 owner/home/agent 拥有。来源 thread/turn 是溯源信息。删除 thread 会删除该会话的消息、公共笔记及依附这些消息的任务，不删除任何长期记忆，不修改记忆内容 revision 和访问统计。

删除会话后，已经抽取的记忆继续跨会话使用。要撤回某条记忆，发送明确遗忘消息；要清空记忆，使用独立 clear；注销用户使用 admin purge。这三种操作均不能从“删除聊天记录”隐式推断。

删除会话会提升 owner generation 并撤销该 owner 的在途快照，防止已删除的公共对话被旧 Dream 快照提交。存活任务重新读取数据，已完成的记忆不回滚。对话来源被删除后，记忆条目内保留的 source ID 可能无法再解析到原话，这是允许且明确的溯源缺口。

## 持久队列与 worker 池

```mermaid
flowchart TD
    M[消息事务落库] --> Q1[owner/home/agent A 队列]
    M --> Q2[owner/home/agent B 队列]
    M --> Q3[owner/home/agent C 队列]
    Q1 --> S[公平轮转调度器]
    Q2 --> S
    Q3 --> S
    S --> W[有界 worker 池]
    W --> C[检查 lease / generation / revision 后原子提交]
    W --> F[失败：正常队列最多 3 次尝试]
    F --> D[独立 dead 队列]
    D --> N{正常分区排空且无可调度正常任务}
    N --> R[补偿一次]
    R --> C
    R --> H[再失败：review + 持久通知 outbox]
    H --> O[独立 admin UDS 人工作业台]
    O --> A[重试 / 丢弃任务 / 手动维护]
```

- `maintenance_queues` 保存每个分区的上次调度次序和最后成功消息位置。内存不为每个用户无限创建常驻 worker；一个 worker 每次领取一个分区任务。
- 同分区普通任务 FIFO，跨 thread 也互斥；分区间按 `last_dispatch` 轮转，较早的大队列不能持续抢占小队列。
- memory 分区为 owner/home/agent；summary 另以 thread 为分区并使用独立 worker，避免笔记压缩长期占满记忆 worker。
- 默认 memory workers=2，可配置1–4。模型维护通道的并发跟随 worker 数；前台上限2，笔记上限1，全部模型请求另有总并发4上限。
- 外部模型、SQLite 和 CPU 仍是共享物理资源；队列隔离与公平性不等于无限吞吐，也不保证所有负载下的召回SLA。

每个分区最多128个未完成任务（包括dead），全局最多1024个未完成任务；达到上限，消息和入队事务一起回滚并返回容量错误，调用方以相同幂等ID稍后重试。未完成任务不被静默丢弃。已完成/取消任务最多保留2048条，空分区索引随清理删除。

## 失败、补偿和人工通知

正常尝试失败使用有限退避；第三次失败写入 `dead_jobs.pending`。只有该分区没有pending/running，且当前 worker 没有可调度的正常任务时才领取 dead。正常任务到达后优先处理；dead不会卡住同分区新消息。

补偿使用当前快照，不复用旧模型结果。若该分区已有更晚的成功消息，旧任务提出新的记忆/笔记写入会被拒绝并转人工，避免晚执行的旧事实覆盖新事实。这个策略较保守：部分本可安全合并的旧任务也会要求人工判断。

补偿再次失败时，同一事务写 `review` 与 `maintenance_notifications`，后台任务停止自动重试。通知只含稳定错误、job ID和时间等诊断；日常日志不写原始对话、记忆、身份凭据。人工可通过 inspect 读取其有权维护的原始消息。

通知采用持久 outbox 拉取方式：独立 admin socket 提供 notifications、inspect、resolve。通知读取不确认；成功处置才确认，人工重试再次失败会重新打开。重启和重复轮询不会丢失未确认通知。**本服务不会自行发送邮件/聊天消息，接入方需将该 outbox 接入人工工作台。** 没有消费者时待办仍在数据库中，不能宣称某个人已经收到通知。

## 人工决定

- retry：允许再进行一次补偿；仍失败重新进入review，不形成无限重试。
- discard：取消指定失败任务，保留对话及已有记忆。
- manual：操作者先inspect当前记忆与原话，然后提交有界私有正文/替换ID，或公共类别更新；要求当前revision且分区空闲。整个决定、记忆更新与通知确认处于同一事务。

人工私有正文进入active，不绕过Dream直接创建画像。没有机器可核对的原文证据时不会打用户自述标签。summary任务仅支持重试或丢弃。普通agent不能通过retry或memory/write绕开人工接管。

所有管理员请求仍要求已验证owner/home，并显式选择agent；job ID必须属于该作用域。独立admin socket应绑定专用运维UID，不向普通agent授予该socket访问权。

## Profile：语义判断与程序约束

extract新增事实先进入active，读取现有profile供理解，但不能通过upsert目标直接撤下画像。程序生成完整子句候选；Dream先以 `profile_stability` 分别判断描述对象与时间性质；程序仅允许本人且内在持久或有明确长期证据的候选，再以 `profile_maintain` 选择提升/移除/降级ID，最后由 `profile_verify` 核验操作依据。

稳定性目标为未来一两年仍成立，允许开放职业、出身地域、长期生活特征。爱好只有明确长期证据才可提升；短期尝试或普通“喜欢”均留active。程序不生成或改写画像文字，只移动已准入的完整子句，保留其余事实。只有稳定性阶段通过的候选允许提升；删除须有当前用户消息并通过独立审核；ID、作用域、重复操作、容量、revision和事务由程序约束。

提案纠正最多一次（maintenance_policy.profile_correction_retries=1，可设0），共享总deadline，不增加无界循环；有效语义否决保持原profile，作为不变更决定返回，不反复请求批准；格式/依赖失败才进入重试和dead。初始结构复杂的输出契约已简化为ID选择，避免文本、来源、稳定性标签互相矛盾。

程序不以固定职业词表判断画像。独立阶段共享端侧模型，错误仍可能相关，因此真实语义集、人工抽查及生产监测仍有必要。

## 升级和验证

schema9新增调度、dead与通知表，保留schema8记忆/访问统计并导入存量任务。旧dead进入一次补偿流程；历史profile不在SQL升级时根据正则重新分类，后续Dream逐步审查。数据库版本升级不可用旧二进制直接回滚；部署前应停写并备份数据库。

本地验证、真实模型结果及边界见 [RELIABILITY_VALIDATION.md](RELIABILITY_VALIDATION.md)。接口字段见 [API.md](API.md)，可执行命令见 [TESTING.md](TESTING.md)。

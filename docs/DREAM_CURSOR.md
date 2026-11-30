# Dream 公共对话增量维护与全局使用统计

## 公共对话游标

游标属于 `(owner_id, home_id, agent_id)` 私有记忆分区，跨 thread 持久保存。
Dream 的 `context_relevance` 输入来自同一 owner/home 的公共消息表，只读取 master-agent 投影的 user 和 assistant 原话；不读取日常笔记，也不拿私有触发消息代替公共对话。
排序依据持久 seq，模型输入保留 role、thread、turn 和 seq。BM25 只检索正文，避免线程名等元数据影响相关性。

1. 私有记忆任务被领取时读取游标，并固定当前公共消息最大 seq 为本任务上界。
2. 按 seq 正序读取 `(cursor, through_seq]`，每批最多64条消息、32768字节正文，保留整条消息。上下界包含多个公共 thread，不限定今天。
3. 程序按对话正文选取未被替代、未被冲突检查阻止的 outdated 候选，最多12条/3072字节；模型最多选5个现有 ID。没有公共消息或没有相关冷候选时，不调用相关性模型。
4. 首批执行现有提取及分阶段维护；后续批次跳过已经完成的提取和主整理，继续冷冲突复核、相关性判断和容量控制。
5. 每批的记忆、统计、游标和任务状态同事务提交。相关性失败、游标 CAS 失败、revision/lease/generation 失效，均不提交本批任何变更。
6. 尚有后续页时，同一个任务重新排队，保留固定上界；当前分区 FIFO 保证后续私有事件不越过它。`extraction_done` 防止重做已提交的原事件提取。重试不会重复增加已提交页的计数。
7. 当前任务开始后新增的公共消息由下一次私有维护任务处理，不会无限延长当前任务。

游标通过 `/v1/maintenance/status` 的 `dream_cursor` 查询，数据库重启后保留。清空私有记忆撤销在途任务并推进游标到清空屏障，避免历史消息重新影响已清空的记忆。删除线程同样使在途旧快照失效。

现有触发方式仍是私有记忆维护任务；仅写公共消息不会立即为每个 agent 扇出维护任务。分页保留消息正文，但超长对话可能在消息边界拆页，页面之间不额外回放已处理内容。候选仍有 BM25 的词面局限，这些变化不保证任意语义改述都能命中。

## 全局统计与容量

```text
access_count = 初始1 + 实际API召回次数 + Dream有效选中次数
last_use = max(created_at_ms, last_accessed_at_ms, last_recalled_at_ms)
days_since_last_access = floor(max(0, now - last_use) / 24小时)
time_score = access_count * exp(-0.1 * days_since_last_access)
```

Dream 选中时，`access_count` 和 `context_hits` 各增加1，`last_accessed_at_ms`、`last_recalled_at_ms` 不变。
真实 API 召回时，`access_count` 和 `recall_count` 各增加1，并更新访问时间。两层共用同一条目的统计，不在升层或降层时重建。
`last_promoted_at_ms` 只是升层审计，不能用它重置衰减年龄。

例如一条记忆20天未访问、access_count=3，Dream选中后为4，score由 `3*exp(-2)` 变成 `4*exp(-2)`，而不是4。
active超过2048字节时按score最低者降入outdated；outdated超过10240字节时按score最低者删除。
刚选中的旧记忆也参与容量竞争，可能留在outdated，但本次有效选择仍计入访问频率。

后台提交使用原快照计算并发访问增量，再与当前已保存计数相加，避免Dream与前台召回同时发生时丢失次数。
真实召回导致升层等结构变化时仍按revision拒绝旧快照并重试，不绕过版本检查。

## 2秒模型等待后的检索回退

```text
fallback_score = 0.7 * norm(BM25_score) + 0.3 * norm(time_score)
norm(x) = x / max(x)
```

先从完整active+outdated排除已被替代、无词面相关性的条目，再在该相关集合中分别归一化两种分数。
时间分归一化通过 `exp(log_score - max_log_score)` 计算，等价于除以最大值并避免指数下溢。
没有相关候选返回空；最多返回5条。模型等待上限2000ms包含排队及格式恢复，总请求默认2100ms（另留100ms用于存储复核与统计），响应仍标记degraded及原因。

## 验证

`tests/dream_cursor.rs` 覆盖权重分界、跨页完整性、固定上界、提取一次、游标持久与分区隔离、公共角色、失败回滚、重复提交、并发统计、清空屏障、迁移与旧记忆容量竞争。
旧“升级重置年龄”的测试预期根据新合同替换，其他事实保真Gold保持不变。
`scripts/evaluate_dream.py` 先写公共user/assistant上下文，再触发私有维护，并检查游标、access_count增加及年龄不变；合成前置记忆与自然写入质量分开报告。

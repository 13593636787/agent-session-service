# 存储、队列与迁移

## 当前 schema 11

SQLite WAL 是唯一事实源；模型调用不占数据库事务。private_memories 的主键为 owner/home/agent/id，仅 `kind='memory'`，没有三层字段或superseded链。source_thread_id/source_turn_id为出处，不建立删除会话即删除记忆的外键。

private_state保存revision、changes、barrier及dream_cursor。turns/private_messages/public_messages保存轮次与原始消息，summaries保存公共笔记。`shared_memories` 按 `(owner_id,home_id,id)` 保存公共记忆条目，`shared_category_state` 保存类别 revision 和 CAS 时间；`shared_sources` 记录来源。jobs保存memory/dream/summary任务；dead_jobs和maintenance_notifications维护失败与人工处理。

## 并发与原子性

独立分区为owner/home/agent，summary另外按thread分区。同分区memory与dream互斥，默认2个记忆worker（配置1～4）加独立summary worker。memory按消息FIFO，正常extract优先于Dream。Dream待执行任务可合并。每分区128个任务，全局1024个未完成/失败任务为现有背压边界。

每次claim建立lease和attempt，finish校验lease、attempt、generation和memory revision。前台touch同时更新访问统计与revision；后台旧快照必须重试，不能覆盖访问或错误继承旧score。失败三次进dead，再次恢复仍失败进入review及异步人工通知。

extract独立提交；final提取事件结束后排Dream，Dream结果和游标同事务提交。分页成功后续页仍为同一任务，失败只重做未提交页面。公共/私有清空取消对应记忆任务并提升barrier，旧轮不能重新提取；删除上下文会使相关在途快照失效，但保留持久记忆。

## 容量

每memory分区最多200条。新/更新正文每条512字节，证据最多2048字节；Dream最多16组合并、32项删除。旧迁移正文可保留至原有4096字节边界。API不再受2KB总正文窗口限制。

Dream背景每页64条消息/32768字节；消息16KiB、完整轮64KiB；原始消息不设全局硬条数上限（清理交由用户主动触发 `/v1/threads/delete` 或 `/v1/admin/purge`），查询路径通过 `private_messages_fts`（作用域二元组 FTS5 倒排索引）及局部/复合 B-Tree 索引避免全表扫描。模型请求正文设1MiB上限用于全200条输入，模型本身仍可能有更低的context限制，超限会失败并走重试/人工恢复，不静默删掉输入记忆。

## 从 v9 升级

1. 停止旧进程，备份数据库及WAL，先在副本验证迁移。
2. schema10重建private_memories，将三层未被superseded的条目统一为memory，原文、ID、出处、次数与访问时间保持。
3. schema11为消息增加 `lang`，为 private memory 增加 `recall_triggers_json`；旧数据使用 `zh-Hans` 和空触发词默认值。
4. 超200条按相同时间/次数score保留前200。此步骤会淘汰最低项，备份用于审计恢复；不对正文静默截断。
5. jobs加入dream种类，移除旧extraction_done，保留消息事件、dead和通知关联。旧1～8结构先经过原有结构迁移再统一到10；过时三层容量重排不再执行。
6. 同事务更新版本，恢复外键检查。公共记忆、上下文和笔记不重写。

schema大于11、application_id不符、未知无版本旧数据库均拒绝打开。数据库文件使用0600权限。重启不会重复迁移。

## API迁移

`/v1/memory/private/state`：profile/active/outdated改为memory；active_bytes改为content_bytes；limits改为memory_items/new_memory_text_bytes。MemoryEntry的tier和superseded_by删除，新增kind、`create_time`、`validity_date`和`recall_triggers`。召回会先按当前本地日期过滤已过期的有效期记忆。usage删除冷热统计，保留access_count/recall_count/last_recalled_at_ms。

`/v1/memory/private/recall`删除自动profile返回；全部需要的记忆通过memories返回，最多5条。请同步更新调用方。

模型配置需同步移除已删除的profile、cold和verify token_limits；参考当前 `config/service.example.toml`。没有静默兼容这些旧配置键。

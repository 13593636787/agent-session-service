# 记忆写入、维护和召回

私有成功维护只使用extract和autoDream两个角色。extract 实际新增、修改或删除的 memory 条目数持久累计在 Dream 门中；final assistant memory 事件提交后，只有累计达到5条才入队 Dream，无变化的重复提取不计数。分页 Dream 在最后一页成功后推进游标并重置门，失败时不推进游标、不重置门。结构纠错保留，但没有后置verify。autoDream 的一次提案包含独立的 `triggers`、`merges` 和 `deletes`：`triggers` 只更新已有记忆的 `recall_triggers`，`merges` 合并并重新整理触发词，`deletes` 处理有证据的失效记忆。root schema 恢复后，只有一个源 ID 的 merge 是兼容 no-op，程序逐项跳过且不影响其他 merge；有效 delete 优先于重叠 merge，任何包含已删除源 ID 的多源 merge 都跳过整项，避免提交半合并结果。证据不足的 delete 仍是 no-op，不占用 ID，也不阻止同批合法 merge。`triggers` 与其他操作的重叠、非法 ID、重复有效删除和合法多源 merge 之间的冲突仍保持严格拒绝。召回使用 fielded BM25F top20，加 score 补充10条，交模型选最多5条；模型输入包含业务时区当前时间及每条候选的 `create_time`/`validity_date`，用于排除疑似未标注过期的事实并按较新创建时间处理冲突。

完整架构图、各阶段输入输出、统计继承和事务边界见 [整体设计](../DESIGN.md)。接口见 [API](API.md)，容量和验收见 [SPEC](../SPEC.md)，实际质量与延迟见 [单层评测报告](SINGLE_MEMORY_EVALUATION.md)。

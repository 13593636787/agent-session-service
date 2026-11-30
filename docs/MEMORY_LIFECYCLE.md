# 记忆写入、维护和召回

私有成功维护只使用extract和autoDream两个角色。结构纠错保留，但没有后置verify。BM25 top20加score补充10条交模型选最多5条。

完整架构图、各阶段输入输出、统计继承和事务边界见 [整体设计](../DESIGN.md)。接口见 [API](API.md)，容量和验收见 [SPEC](../SPEC.md)，实际质量与延迟见 [单层评测报告](SINGLE_MEMORY_EVALUATION.md)。

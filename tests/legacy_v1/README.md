# v1 三层架构历史测试

这些文件保存版本1的 profile/active/outdated、升降级和独立 verifier 行为，供迁移审计；Cargo 不会编译该子目录。

现行替代合同位于 `tests/single_memory*.rs`；混合测试中的公共记忆、笔记、隔离、消息队列、身份、上下文检索和存储事务仍在顶层运行。

部分 v1 用 mock verifier 的拒绝结果断言语义安全。v2 不再调用 verifier，因此这些断言不能机械改为通过；实际语义质量使用冻结的 `evaluation/single_memory_v2.json` 与 NAS 模型评测，报告中列出遗漏与误召回。程序仍独立验证 ID、证据来源、容量、事务、隔离和游标。

`schema_v9.sql` 是 v9→v10 迁移测试的旧输入，禁止随新 schema 同步改写。

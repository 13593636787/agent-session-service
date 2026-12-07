# agent-session-service

面向 HA Agent、Master Agent、UClaw 及可扩展 Agent 的端侧会话与记忆服务，使用 HTTP over UDS、SQLite 和端侧 Qwen3.5-4B。

当前私有记忆采用**单一 memory 集合**：extract 参考全部最多200条记忆，autoDream 根据游标后的原始对话整理冲突和冗余。取消三层架构及独立 verify 链。公共记忆仍严格维护六类结构化设置。

## 文档

- [整体设计与六条完整流程](DESIGN.md)
- [功能规格与验收合同](SPEC.md)
- [客户端 API 指南：逐接口示例、A36/A37 调用时序与 HA 偏好接入](docs/API.md)
- [上下文与日常笔记](docs/CONTEXT_AND_NOTES.md)
- [存储与迁移](docs/STORAGE.md)
- [测试操作](docs/TESTING.md)
- [单层记忆实测报告](docs/SINGLE_MEMORY_EVALUATION.md)

## 运行

在本项目根目录执行，使用 Rust 1.96 或以上：

```sh
cargo build --release --locked
cargo test --locked -- --test-threads=4
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo clippy --all-targets --locked -- -D warnings
mkdir -p data
cp config/service.example.toml data/service.toml
# 按现场实际值填写模型 UDS、Agent UID、服务 socket 和数据库路径。
./target/release/ug-agent-sessiond --config data/service.toml
```

生产环境每个 Agent 使用独立受信 UID、socket 和一个显式的 `public_writer` 配置。示例由 `ha_agent` 承担公共写者，`master-agent` 与 `uclaw` 是独立私有 Agent；新增 Agent 只需追加 `[[agents]]`。示例不包含密码或 OpenID。NAS 上现有模型不由本服务安装或替换。

## 能力与边界

公共上下文维护日常笔记和最近两轮；私有上下文支持指定近轮数及跨天精确检索。公共记忆支持别名、澄清默认、媒体、音量、语言与回复偏好。私有记忆跨 thread 复用，删除会话不删除记忆。

私有召回为正文与 `recall_triggers` 的 fielded BM25F top20 + score 补充10条，LLM选最多5条；默认3s模型超时（调用方可通过 `/v1/memory/private/recall` 的可选 `timeout_ms` 参数指定本次模型超时，未传或无效时默认3s）后确定性降级，配置可显式调大。schema11将旧三层有效条目迁入memory并增加语言与触发词字段，升级前备份数据库。`/v1/memory/private/state` 返回 `memory`，不再返回 profile/active/outdated。

## 源码

`src/lifecycle.rs` 编排任务；`src/extraction/` 负责公共/私有提案准入；`src/memory_stages/dream.rs` 负责单次整理；`src/memory.rs` 负责统计评分与容量；`src/retrieval.rs` 和 `src/recall.rs` 负责 fielded BM25F、时间/频率评分和召回；`src/store/` 负责持久化、游标、分区队列及人工维护；`prompts/` 为当前模型角色提示词。

## 版本 2：单层记忆，Extract + Dream

私有记忆使用单一 memory 集合；Extract 更新现有记忆，独立 Dream 按原始对话游标合并、清理。Qwen 维护任务（公共/私有 Extract、Dream）默认指定 `id_slot=3`，召回默认 `id_slot=0`；通过 `[model.slots]` 配置，JSON 格式纠正沿用同一槽位。槽位容量依赖模型部署，200 条不代表必然满足 token 上限。

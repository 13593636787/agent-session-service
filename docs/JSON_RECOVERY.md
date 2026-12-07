# 模型 JSON 恢复与宽容结构规范化

模型输出是不可信数据。服务先保证只有一个结构明确的 JSON 根对象，再由任务级规范化器补齐展示字段和修正可确定的结构错位；证据、ID、主体范围、凭据、容量和破坏性操作授权继续由确定性准入代码校验。

## 处理顺序

1. 严格 load，拒绝重复键和多个竞争答案。
2. 使用 `jsonrepair-rs`（依赖别名 `json-repair`）做标准语法修复。
3. 再次严格 load，重复键和多根对象仍被拒绝。
4. 按任务规范化对象：
   - 提取任务缺省 `shared`/`private` 时补空数组；
   - 缺省字符串补 `""`、数组补 `[]`、可选替换 ID 补 `null`；
   - 未知展示字段忽略，不进入存储和模型上下文；
   - `insert`、`update`、`delete` 是当前协议；`upsert` 只用于旧客户端/旧数据兼容读取；
   - dream 的 `triggers`、`merges`、`deletes` 错放进另一个根数组时，将可识别的根结构提升到顶层。
5. 执行业务准入。缺失 evidence、未知 ID、跨 owner、凭据、无显式声明的公共设置和容量越界不会被补造成合法操作。

严格对象边界用于阻止裸文本或 JSON 数组被误当成任务结果。字段缺失不再等同于 schema 崩溃，但抽掉业务字段后形成的空操作不会被解释成新的用户事实。

## 提取操作

公共和私有提取都使用：

- `insert`：新增；公共条目 ID 为空，私有 `target_ids` 为空。
- `update`：更新。公共条目缺省 `id` 时，程序只按可确定的业务键唯一匹配：
  - `device_aliases` 使用 `alias`；
  - `clarification_defaults` 使用 `command`；
  - `volume_preference` 和 `locale_preference` 在类别只有一个条目时使用该条目。
  找不到唯一目标时将带证据的更新按新增处理；存在多个相同业务键时不会猜测。
- `delete`：删除；必须使用已有 ID。

内部存储继续把 insert/update 统一映射为 `upsert` 的增量写入语义，避免改变 revision 和事务协议。未返回的条目不会被删除。

## Dream 根结构修复

Dream 必须返回：

```json
{"triggers":[],"merges":[],"deletes":[]}
```

若模型把 `deletes` 放入 `merges`，或把 `merges/deletes` 放入 `triggers`，程序会移出嵌套根字段并追加到对应顶层数组。嵌套对象若同时携带合法条目的其他字段，会保留该条目。修复不会补造 ID、evidence seq 或合并正文。

## 重试

语法纠正最多执行 2 次。每次重试都发送完整模型对话：

```text
user(original task input)
assistant(original invalid output)
user(error + correction requirements)
```

第二次纠正仍失败时再追加第二个 assistant/user 对，因此最多形成 5 条非 system 消息。`config/service.example.toml` 的 `json_repair_retries` 默认 2，允许范围 0..2。

业务准入失败也最多重试 2 次。extract 和 dream 会保留被拒绝的原始输出及稳定错误码，并把此前所有尝试作为完整对话追加。所有尝试共享调用方 maintenance deadline，不形成开放式 model/tool loop。`note_compress` 是纯文本，不启用 JSON 恢复。

## 安全边界

- 重复键、截断的响应体、多个 choice、tool call 和非成功 HTTP 响应不会被 repair 成授权结果。
- 缺省 evidence 只在内存中形成空值，最终仍因无法与用户原文核对而失败或触发纠正。
- 模型不能通过未知字段提供 executable、argv、权限、owner、home、agent 或可信 ID。
- 修复成功与模型首次格式正确分开记录；修复后的业务失败不计为格式通过。
- 首次错误、原始模型输出和纠正诊断不写日志或公开错误响应。

task2–task4 的离线评测器使用官方 Python `json-repair` 包复现语法恢复边界，依赖固定在 `scripts/task_eval_requirements.txt`。服务运行时使用 Rust `jsonrepair-rs`。

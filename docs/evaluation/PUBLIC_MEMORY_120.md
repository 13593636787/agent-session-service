# 公共记忆 120 轮评测

## 覆盖范围

稳定输入位于 `evaluation/public_memory_120.jsonl`，共 120 条：

| 分组 | 用例数 | 覆盖 |
|---|---:|---|
| device_aliases | 18 | alias/map 新增、更新、删除、无效 |
| clarification_defaults | 18 | command/clarify 新增、更新、删除、无效 |
| media_preferences | 18 | 四个偏好数组新增、更新、删除、无效 |
| volume_preference | 18 | 0..100 音量值新增、更新、删除、无效 |
| locale_preference | 18 | zh-Hans/en/de 新增、更新、删除、无效 |
| reply_preferences | 18 | 文本、语气、称呼和格式偏好新增、更新、删除、无效 |
| mixed | 12 | 多类别新增、更新、删除及有效/无效混合 |

无效输入包括即时设备执行、问句、假设、一般知识、日常习惯、一次性音量调整和普通兴趣。

## 评测边界

评测器位于 `scripts/evaluate_public_memory_120.py`，按正式服务的语义执行：

1. 严格 JSON 解析；失败时使用标准 `json-repair`。
2. 缺省字段补空、未知展示字段忽略。
3. 媒体四数组缺失或空字符串转空列表。
4. 公共 update 缺省 ID 时，按 alias、command、单条媒体聚合项、单条音量或单条语种推断。
5. 单条明确删除消息漏写 evidence 时恢复为完整用户消息。
6. 业务拒绝最多重试两次，并携带完整 `user/assistant/user` 对话。
7. 模型输出和最终服务状态分开评分。

评测器最多允许 4 并发；NAS 模型只通过临时 UDS 代理访问，不修改 NAS 服务或数据库。

## 执行

安装评测依赖：

```sh
python3 -m pip install -r scripts/task_eval_requirements.txt
```

启动临时模型代理，另一个终端运行评测：

```sh
PYTHONPATH=scripts python3 scripts/evaluate_public_memory_120.py \
  --model-ready /tmp/agent-session-model.json \
  --output-json reports/public-memory-120.json \
  --output-md reports/public-memory-120.md \
  --concurrency 3
```

使用已有的真实模型原始响应复评分，不重新生成模型内容：

```sh
PYTHONPATH=scripts python3 scripts/evaluate_public_memory_120.py \
  --rescore-json reports/public-memory-120-raw.json \
  --output-json reports/public-memory-120.json \
  --output-md reports/public-memory-120.md
```

## 正式 daemon 端到端评测

脚本 `scripts/evaluate_public_memory_e2e_120.py` 不再直接调用模型，而是：

1. 为每条用例创建独立 owner/home，并通过 `src/schema.sql` 预置该轮的公共记忆前态。
2. 启动正式 `ug-agent-sessiond` release 二进制。
3. 通过配置为公共写者的真实 UDS 调用 `/v1/messages` 写入 user；早期 fixture 使用 master-agent，生产示例现为 ha_agent。
4. 等待该 thread 的真实 memory maintenance job 完成，检查 dead 队列。
5. 调用 `/v1/memory/public/state` 读取持久化结果。
6. 对新增 ID、更新目标、删除目标、未涉及条目不变和类别数量逐项断言。
7. 保留每条消息、前态、期望操作、最终状态、job 状态和耗时。

完整运行：

```sh
PYTHONPATH=scripts python3 scripts/evaluate_public_memory_e2e_120.py \
  --model-ready /tmp/agent-session-model.json \
  --binary target/release/ug-agent-sessiond \
  --output-json reports/public-memory-e2e-120.json \
  --output-md reports/public-memory-e2e-120.md \
  --workers 4
```

模型可以连接真实 NAS，也可以使用 `scripts/replay_public_model.py` 回放已经采集的真实 Qwen 原始响应。回放只替换模型 I/O，消息 API、`eligible_upserts`、重试、规范化、准入、SQLite revision、事务提交和最终 state 全部运行正式代码。

## 2026-12-02 正式服务实测

NAS 上的 `Qwen3.5-4B-llm` 恢复后，使用修复后的 release daemon 重新执行了 120 条正式端到端用例。每条用例使用独立 owner/home 和 SQLite 前态，通过 `/v1/messages` 写入 user 与 final assistant，并等待真实 maintenance job 完成。

- 最终维护：**118/120（98.3%）**。
- 无效输入：**24/24**，均未进入公共记忆模型，也没有产生误写入。
- 六类有效输入前置过滤误杀：**0/96**。
- 多类别混合：**10/12**。
- device_aliases、clarification_defaults、volume_preference、locale_preference、reply_preferences：均为 **18/18**。
- media_preferences：**18/18**。
- 完整链路（含 user 抽取与 final assistant 去重）延迟 p50/p95/max：**5481.81 / 7092.80 / 39506.54 ms**。
- dead memory job：**0**。

`Policy::eligible_upserts` 的直接合同回归覆盖全部 120 条输入：无效输入必须返回空集合，有效输入必须包含 fixture 要求的所有类别。当前测试通过 `tests/public_memory_incremental.rs::public_preflight_covers_every_expected_category_in_the_120_case_contract`。在这次全链路采集中，24 条无效输入全部未产生模型调用。前置过滤会为部分有效输入给出额外类别提示；这些只是模型候选范围，最终仍由模型和确定性准入裁决，不计为误杀。

真实公共抽取共发生 97 次模型调用：

| 指标 | 结果 |
|---|---:|
| 原始严格 JSON | 1 |
| 标准 `json-repair` 后成功 | 96 |
| 最终 JSON 解析失败 | 0 |
| 任务级结构规范化发生作用 | 2 |
| 语义纠正重试 | 1 |
| HTTP/transport 错误 | 0 |

绝大多数模型响应用 Markdown 代码围栏包裹，因此原始文本不是严格 JSON；标准 `json-repair` 全部恢复成功。两个结构规范化用例补齐了模型遗漏的空字段，没有补造事实。`clarification_add_4` 首次返回空 `shared`，正式链路携带完整原始对话执行一次语义纠正后通过。

逐条复核时发现原 `media_update_10` 期望把既有 `video_dislike: ["旧偏好"]` 错误移到 `music_dislike`。用户的“以后不要推荐喜剧片”是在保留既有影片不喜欢项的基础上新增一项，因此已纠正为 `video_dislike: ["旧偏好", "喜剧片"]`、`music_dislike: []`；模型原始输出和最终 SQLite 状态按该正确语义复评通过。该修正有独立语义依据，没有放宽其他字段。

剩余 2 条失败均为模型语义问题，不是 JSON 恢复或预筛误拦截：

- `mixed_add_three`：“设置观影模式默认关灯”的 `command` 被模型写成“观影模式”，丢失证据中的“设置”动词前缀。
- `mixed_volume_delete_media_add`：“以后不喜欢恐怖片”被模型分类为 `music_dislike`，期望为 `video_dislike`。

另有一条通过用例中，模型额外生成了没有有效证据的 volume delete；确定性准入将其拒绝，未污染最终状态。该现象说明模型输出不能作为写入授权，当前后处理边界按预期工作。

完整逐条报告：

- `reports/public-memory-e2e-live-final.md`：120 条逐项结果、维护前后状态、预筛矩阵、JSON 恢复、每次模型调用、失败诊断和延迟。
- `reports/public-memory-e2e-live-final.json`：完整结构化报告，包括 job 状态和模型原始响应。
- `reports/public-memory-live-capture-final.jsonl`：本次真实 NAS 模型的请求、原始响应和 transport 耗时。

复现正式评测：

```sh
PYTHONPATH=scripts python3 scripts/evaluate_public_memory_e2e_120.py \
  --model-ready /tmp/agent-session-model.json \
  --binary target/release/ug-agent-sessiond \
  --output-json reports/public-memory-e2e-live-final.json \
  --output-md reports/public-memory-e2e-live-final.md \
  --model-capture reports/public-memory-live-capture-final.jsonl \
  --workers 4
```

> 版本说明：本文保留 v1 三层架构的历史设计或评测，不代表当前实现。当前单层 memory 以 [DESIGN](../DESIGN.md)、[SPEC](../SPEC.md) 和 [新评测报告](SINGLE_MEMORY_EVALUATION.md) 为准。

# 历史测试过程与复现记录

> 本页保留历次开发与失败诊断，部分叙述属于当时契约；当前流程以 [TESTING.md](TESTING.md)、[RUNBOOK.md](RUNBOOK.md) 和 [SPEC.md](../SPEC.md) 为准。

## 当前可靠性回归与历史结果

当前契约和验证范围见 [MAINTENANCE_RELIABILITY.md](MAINTENANCE_RELIABILITY.md) 与 [RELIABILITY_VALIDATION.md](RELIABILITY_VALIDATION.md)。本文件后面的历史评测保留当时结果，旧的固定画像字段、跨 Agent 串行及 dead 阻塞描述不再是现行实现。

新增回归为 partition_maintenance、profile_semantics、api_uds；真实模型画像测试需单独指定代理 ready 文件。它只验证预置 active/profile 后的生产画像阶段，不代表完整自然写入或召回性能：

```sh
SESSION_PROFILE_MODEL_READY="$PWD/data/model-ready.json" \
SESSION_PROFILE_REPORT="$PWD/reports/profile-live.json" \
cargo test --locked --test profile_live -- --ignored --nocapture --test-threads=1
```

所有测试最大并发4，NAS评测顺序执行。以下命令均在独立服务根目录执行，HA_ENV_FILE须在使用代理的终端设为实际NAS配置文件路径；不在命令中粘贴凭据。

## 本地确定性门禁

```sh
# 在独立 agent-session-service 项目根目录执行
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --all -- --check
cargo test --all-features --locked -- --test-threads=4
cargo clippy --all-features --all-targets --locked -- -D warnings
cargo build --release --locked
python3 -m unittest discover -s scripts -p 'test_*.py'
```

Rust 测试使用临时数据库与 Unix socket，结束后删除。API 测试通过真实 HTTP 发送消息及查询，包含内核 peer UID 拒绝；模型替身负责可重复的错误注入，验证 timeout、响应体上限、畸形 JSON、重复 JSON key、语义 ID 越界、修正重试及删除期间的结果失效。

`tests/store_lifecycle.rs` 覆盖落库/维护的事务合同；`lifecycle_contract.rs` 覆盖事实证据、梦整理、修正、冷热容量；`recall_contract.rs` 覆盖查询与有限候选选择；`api_uds.rs` 验证服务外部协议；`model_transport.rs` 验证外部模型 I/O。所有测试都使用合成身份，不能把生产 OpenID、账号或会话复制到 fixture。

## 完整本地启动流程

本地服务使用独立 SQLite；只有模型请求通过临时 UDS/SSH 代理发送到 `.env.local` 选定的 NAS。不会调用 NAS 的真实会话写入/设备控制接口，不创建或重启 NAS unit，不写生产记忆。代理自动从已识别服务配置发现模型端点，并在内存解析业务身份，不输出 secret。

准备条件：Linux、Python 3、OpenSSH，以及 `.env.local` 中已有的 `HA_A35_TARGET_HOST`、`HA_A35_TARGET_SSH_USER`、密码或私钥路径、`HA_TEST_OWNER_ACCOUNT`。SSH 端口可由 `HA_A35_TARGET_SSH_PORT` 指定。NAS 账号需要现有的免交互 `sudo -n` 权限，目标业务 owner 必须是非 root 用户。代理会读取运行中的 HA 服务配置，并通过 NAS 上的 `cli-loader -get-openid` 解析身份；不需要把真实 OpenID 复制到开发配置。

终端 1 启动代理并保持运行。以下参数已用脚本 `--help` 核对；路径均位于本地忽略目录：

```sh
# 在独立 agent-session-service 项目根目录执行
umask 077
mkdir -p data reports
chmod 700 data
chmod 600 "${HA_ENV_FILE:?set path to your local NAS env file}"
chmod u+x scripts/model_proxy.py
python3 scripts/model_proxy.py --help
python3 scripts/model_proxy.py \
  --env-file "${HA_ENV_FILE:?set path to your local NAS env file}" \
  --socket "$PWD/data/model-proxy.sock" \
  --ready-file "$PWD/data/model-ready.json" \
  --known-hosts "$PWD/data/nas_known_hosts" \
  --timeout 120
```

看到 `{"status":"ready",...}` 后继续。`--known-hosts` 使用专用主机密钥记录，首次连接接受新 key，已知 key 变化会失败；可以预先放入管理员确认的 known_hosts。ready JSON 只保存本地模型 UDS、模型名、接口等非敏感字段，不包含账号、密码或 OpenID。Ctrl-C 退出会清理代理 socket 和 ready 文件；不要在仍有测试调用时关闭代理。

终端 2 编译并生成本机专用开发配置，然后启动服务。此示例把同一开发 UID 映射到两个合成 Agent，故显式开启 `development_mode`；生产必须使用不同可信 UID。

```sh
# 在独立 agent-session-service 项目根目录执行
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked
python3 - <<'PY'
import json
import os
from pathlib import Path

root = Path.cwd()
directory = root / "data" / "dev"
directory.mkdir(mode=0o700, parents=True, exist_ok=True)
directory.chmod(0o700)
model = json.loads((root / "data" / "model-ready.json").read_text())
quote = lambda value: json.dumps(value, ensure_ascii=False)
lines = [
    "development_mode = true",
    "database_path = " + quote(str(directory / "session.sqlite3")),
    "request_timeout_ms = 5000",
    "max_connections = 64",
]
for agent in ["master-agent", "uclaw"]:
    lines += ["", "[[agents]]", "agent_id = " + quote(agent),
              "socket_path = " + quote(str(directory / (agent + ".sock"))),
              "allowed_uids = [" + str(os.getuid()) + "]"]
lines += ["", "[model]"]
for key in ["socket_path", "endpoint", "model", "app_id", "max_response_bytes"]:
    if model.get(key) is not None:
        lines.append(key + " = " + quote(model[key]))
lines += ["", "[recall]", "timeout_ms = 2000", 'timezone = "Asia/Shanghai"']
config = directory / "service.toml"
config.write_text("\n".join(lines) + "\n")
config.chmod(0o600)
PY
./target/release/ug-agent-sessiond --config "$PWD/data/dev/service.toml"
```

终端 3 确认探活后，使用 README 的两条合成消息命令写入完整轮次：

```sh
# 在独立 agent-session-service 项目根目录执行
curl --fail-with-body --unix-socket "$PWD/data/dev/master-agent.sock" \
  http://localhost/healthz
curl --fail-with-body --unix-socket "$PWD/data/dev/master-agent.sock" \
  http://localhost/readyz

# 完成 README 的 user + assistant final 写入后查询维护状态。
curl --fail-with-body --unix-socket "$PWD/data/dev/master-agent.sock" \
  http://localhost/v1/maintenance/status \
  -H 'Content-Type: application/json' \
  -H 'x-openid: synthetic-owner' -H 'x-home-id: synthetic-home' \
  -H 'x-subject-kind: user' -H 'x-speaker-verification: verified' \
  -d '{"thread_id":"demo"}'

# 待 memory 任务完成，再验证跨 thread 的公共记忆召回。
curl --fail-with-body --unix-socket "$PWD/data/dev/uclaw.sock" \
  http://localhost/v1/memory/public/recall \
  -H 'Content-Type: application/json' \
  -H 'x-openid: synthetic-owner' -H 'x-home-id: synthetic-home' \
  -H 'x-subject-kind: user' -H 'x-speaker-verification: verified' \
  -d '{"thread_id":"another-thread","query":"打开宝宝房的灯"}'
```

`/readyz` 只检查数据库与模型 socket 可连接，返回 `model_inference_checked:false`；真实推理可用性由消息维护和模型评测确认。维护仍 pending/running 时空召回不代表失败；出现 dead 时先检查 `last_error`；自动补偿失败进入 review，经独立 admin 接口处置。停机先在终端 2 Ctrl-C，让 daemon 取消并等待任务退出，再停止终端 1 代理。开发 SQLite 会保留，重跑同一消息 ID 会走幂等逻辑。

## NAS 真实 Qwen 评测

运行终端 1 的代理后，以下命令会自行启动和停止临时 daemon，不需要启动上述手动开发 daemon。完整模式显式使用刚构建的 release 二进制，避免误用旧 debug 文件：

```sh
# 在独立 agent-session-service 项目根目录执行
python3 scripts/evaluate_live.py --help
python3 scripts/evaluate_live.py \
  --model-ready "$PWD/data/model-ready.json" \
  --binary "$PWD/target/release/ug-agent-sessiond" \
  --output reports/live-evaluation.json
```

只运行单次模型任务：

```sh
python3 scripts/evaluate_live.py \
  --model-ready "$PWD/data/model-ready.json" \
  --model-only --fixtures evaluation/model_cases.jsonl \
  --output reports/model-evaluation.json

python3 scripts/evaluate_live.py \
  --model-ready "$PWD/data/model-ready.json" \
  --model-only --fixtures evaluation/recall_extended.jsonl \
  --output reports/recall-evaluation.json
```

只复测私有生命周期（六条事实、独立画像维护、兼容事实共存、明确遗忘），或诊断满窗口召回：

```sh
python3 scripts/evaluate_live.py \
  --model-ready "$PWD/data/model-ready.json" \
  --binary "$PWD/target/release/ug-agent-sessiond" \
  --skip-model-cases --focus lifecycle \
  --output reports/lifecycle-evaluation.json

python3 scripts/evaluate_capacity.py \
  --model-ready "$PWD/data/model-ready.json" \
  --binary "$PWD/target/release/ug-agent-sessiond" \
  --samples 3 --output reports/capacity-evaluation.json
```

容量诊断直接向临时本地 SQLite 填入精确 2048 字节的 40 条合成候选，分别测受2000ms模型等待、2100ms请求预算限制的完整 API 和不受该预算限制的原始模型调用。报告区分 `api_correct_evidence_count`、`api_model_success_count`、`api_degraded_count`；字面降级命中不等于模型成功。该诊断不证明这些事实经过完整抽取/独立分层维护 写入，也不是生产延迟门禁。

完整模式会启动自己管理的临时 daemon、合成 owner/home/thread，执行六类别写入/冲突、跨 thread 记忆、跨用户/Agent 隔离、临时/假设负例、摘要、日期关键词搜索、近两轮澄清及模型候选选择。结束后 SIGTERM 并等待退出；结果、合成 SQLite 备份及运行日志写入忽略的 reports。脚本失败会保留失败用例并返回非零退出码。运行时不要同时进行无关模型压测，也不要在手动 daemon 仍有后台维护时开始计时，以免混入另一作业的模型排队耗时。

## 判分

稳定语义输入放 evaluation JSONL，单次真实返回不反写 Gold。合成 fixtures 描述预期事实、必须为空的候选、完整日期原词、最多五条 ID 等。失败保留原判分和合成输出，修改实现/提示词后重新跑；不得通过增加允许集合、移除失败用例或只统计成功响应来获得绿色。

必须分别看：

1. **格式正确率**：模型是否返回完整 JSON 和固定字段。服务一次纠错或显式私有遗忘的额外一次 ID 选择恢复，均不能混写成原始单次模型成功；应从任务日志分别统计。
2. **写入事实质量**：准入后 SQL/state 是否包含全部正确偏好、无临时/假设污染；仅 jobs=done 不代表抽取内容正确。
3. **摘要质量**：实体、日期、数值、否定/更正及澄清结果是否保真，精炼是否≤200字节、维护前>4096才压缩、存储是否≤4297字节；不能只检查长度。
4. **召回质量**：相关记录真实存在、检索只在指定权限范围；空结果必须符合问题语义，不能把漏存后的快速空答当作通过。
5. **延迟与降级**：每个接口的样本数、p50、p95、最大值、2s内比例及degraded数量。空闲短样本不代表并发/长上下文/模型繁忙时的 SLA。

私有语义召回模型等待上限2000ms，总请求默认2100ms，额外100ms预算用于版本复核和访问统计。发生 timeout/invalid output 时，响应有明确 degraded/reason；有界降级不等于模型语义命中。后台抽取/精炼/压缩/分层维护 允许更长共享 deadline，不纳入2秒召回目标。后台失败达到三次进入 dead，正常队列排空后补偿一次，再失败由 admin 接口人工处置。

延迟报告还应注明链路：开发机通过 SSH 代理连接 NAS 与同设备直接 UDS 不等价。本次短样本、替身测试或“2秒模型超时后返回降级”都不能证明生产多用户、混合负载、长历史下的 2 秒 SLA。真实模型报告必须同时满足事实正确率、完整召回率及未降级比例；只取成功样本计算延迟会掩盖超时。

## 发布边界

本地测试不需要 NAS；真实模型评测需要现有 Qwen 服务和可信身份。生产部署必须另行发现现有 supervisor/进程/路径并按固件合同集成。本仓库不安装 unit，不覆盖 HA 二进制，不转换未提供的旧服务数据库，也不声称 HA/UClaw 的 Provider 已完成替换。供应链扫描、长期耐久压力和生产多用户并发验收应在正式集成环境执行。

## 2026-11-26 私有记忆与完整轮次质量门禁

方案与预期见 `docs/QUALITY_PLAN.md`。稳定输入为 `evaluation/private_quality.jsonl`（画像写入/更正/遗忘、active冲突、噪声）及 `evaluation/private_recall_quality.jsonl`（满窗相关/无关查询）。新回归覆盖 HTTP tool/recent/options、UTF-8完整轮次搜索、schema1迁移、字段更新、冷热容量/访问统计、分层维护禁止任意降层及冷合并复活。

```sh
cargo fmt --all -- --check
cargo test --all-features --locked
cargo clippy --all-targets --all-features --locked -- -D warnings
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo build --all-features --release --locked
python3 scripts/evaluate_quality.py \
  --model-ready /tmp/session-memory-model-ready.json \
  --binary target/release/ug-agent-sessiond \
  --output reports/quality-evaluation.json --compressions 3
python3 scripts/evaluate_capacity.py \
  --model-ready /tmp/session-memory-model-ready.json \
  --binary target/release/ug-agent-sessiond \
  --output reports/capacity-evaluation.json --samples 10
```

NAS代理启动方式沿用上文，只读发现既有模型并调用。两个真实模型评测顺序运行，避免彼此争用模型后误报空闲延迟。所有SQLite为临时本地库，结束后删除。报告区分召回正确率、precision/recall、无关查询误召回率、模型成功/降级和延迟。私有API传入全部active及BM25冷候选最多5条。容量诊断中的40条仅是把合成短记忆填满2048字节的固定fixture，不是生产条数限制；raw模型基准没有前台deadline，不可与API延迟混算。

连续摘要压缩入口采用evaluation/note_message_flows.json：初始接近4KiB，连续100条有实体信息的短轮次，每条最多200字节精炼；自然累积后至少观察3次压缩，检查维护前阈值、压缩次数、固定标题及当前关键实体。旧长轮次强制每轮压缩协议已替换，历史失败报告保留。

`scripts/note_fidelity.py` 独立检查压缩后的历史区，不把新追加精炼行放入该检查。固定预期事实组要求主体与属性在同一段，另外报告新增数字标记和原文没有的限定词。`evaluate_notes.py` 和 `evaluate_quality.py` 都记录该结果；这只是确定性保真探针，不能代替完整语义人工检查。旧报告若未运行该检查，其通过数不得解读为摘要保真通过。

旧版本的keep_ids/逐候选facts合同已由note_refine的has_value/refined_dialogue及note_compress纯文本输出替换；note_verify仅用于active合并。对应稳定用例改为精炼更正的主体/时间/否定保留；原dream整体分层用例拆为context_relevance选择及程序分层回归。依据是本次明确的两阶段笔记和三层独立维护要求，不以当前输出修改Gold。历史失败报告保持不变。

## 大量写入与三层质量评测

新增完整说明见 `docs/MEMORY_LIFECYCLE.md`，固定评测协议见 `docs/MEMORY_EVALUATION.md`。
`evaluation/memory_scale.jsonl` 的175轮真实模型写入与 `tests/memory_scale.rs` 的受控200条容量/100次画像更新互为补充。
`evaluation/recall_capacity_matrix.jsonl` 将精确2KiB召回分成词面、语义改述、多目标、上下文与负例，避免仅重复一个同词问题得出总体延迟结论。

失败任务续跑仅允许在临时synthetic数据库中显式执行 `--continue-after-dead`，所有取消计入报告，不能声称自然连续写入通过。

2KiB 复测：真实模型评测逐个串行运行，memory scale 使用1个维护worker，调用并发不超过4；Rust测试用 `-- --test-threads=4`。40条容量候选保留原topic/ID/查询事实，缩短为完整子句后精确2048字节，因此与历史4096字节输入并非仅参数变化，报告须注明这一差异。

消息流回归位于tests/message_note_flows.rs：user优先、最终assistant跳过/兜底、非final/tool、跨thread FIFO、事务失败不打标、标记持久化与schema5→6恢复；笔记追加前阈值、200字节UTF-8截断、压缩失败保留和纯文本transport。maintenance_redesign保留三层维护并更新笔记协议；store_lifecycle的存储合同明确先消费user事件。这些回归纳入恢复后的全量本地测试，实际通过数以对应运行日志为准。

## 当天检索与 JSON 恢复回归

2026-11-26 已恢复测试（取代上文的暂停状态）。`recall_contract` 验证默认今天、明确历史日期、日期规范化、纯噪声零模型调用、设备执行与对话查询区分；日期单测覆盖本地午夜及DST的23小时当天。`model_transport` 与 `model/json_recovery` 覆盖严格解析、尾逗号、外层闭合、完整必要字段提取、重复键/截断拒绝、携带首次错误和原文的单次重试、共享deadline及纯文本压缩。

`evaluation/context_today.jsonl` 测原始模型计划；`evaluation/context_api.jsonl` 与 `scripts/evaluate_context.py` 测完整接口的当天/昨天、整轮tool链、字节/轮数、隔离、知识/设备/噪声负例。检索历史在临时SQL种入，明确不代表写入质量。`scripts/evaluate_suite.py` 串行运行context/public/service/quality/notes/scale/recall/dream/dream_holdout九条轨道，保存源文件/二进制指纹和每轨退出码，失败不改Gold，不并行启动评测进程。模型代理并发上限3。

```sh
python3 scripts/evaluate_suite.py --model-ready /tmp/session-current-model.json \
  --binary "$PWD/target/release/ug-agent-sessiond" --output-dir reports/current-suite
```

NAS网关的强制固定值探针表明当前端点忽略 `response_format`、顶层 `json_schema` 和 `grammar`，因此不把它们作为格式保障。格式恢复由本服务执行，证据准入始终独立。模型原始单次质量、修复后API质量和降级延迟分别报告。

混合主题笔记用例 `evaluation/note_fidelity_mixed.json` 覆盖复诊、采购、展览、借书、物品存放和出行，初始窗口明确标记为SQL种入，此后全部通过message接口写入。最多90轮，达到3次自然压缩后结束；记录实际写入轮数。历史摘要与当前精炼分别校验主体关系、数值、否定、条件，不能只依靠重复模板。

```sh
python3 scripts/evaluate_notes.py --model-ready /tmp/session-current-model.json \
  --binary "$PWD/target/release/ug-agent-sessiond" \
  --fixtures evaluation/note_fidelity_mixed.json --output reports/notes-mixed.json
```

笔记精炼检查必须只针对当前轮次的新增refined记录（last_seq=through_seq），不能从整个旧笔记中找词补足当前轮丢失的事实。压缩检查仅针对压缩后的历史区，不用新追加的精炼掩盖历史丢失。两者均以fixture中预先指定的实体、数字、否定和状态组为准，仍需人工语义抽查。

新增dream专项运行：
```sh
python3 scripts/evaluate_dream.py --model-ready /tmp/session-current-model.json   --binary target/release/ug-agent-sessiond --output reports/dream.json
```
不得与满窗延迟轨道同时运行，以免模型竞争使结果无法比较。真实模型测试只写本地临时合成数据库，不修改NAS生产数据库。


## 提示词与统一提取的验收

先运行 `cargo test --workspace --all-features --locked -- --test-threads=1`、`python3 -m unittest discover -s scripts -p 'test_*.py'` 和 clippy。专项 `private_extract_revision` 覆盖既有记忆输入、长消息精炼、独立约束与访问统计保留、审核拒绝、画像原子字段及跨层 dream 合并。

真实模型统一 runner：

```sh
python3 scripts/evaluate_suite.py \
  --model-ready /tmp/session-current-model.json \
  --binary target/release/ug-agent-sessiond \
  --output-dir reports/prompt-redesign-current \
  --tracks extraction dream dream_holdout dream_merge scale public recall context notes quality service
```

各轨道串行运行，评测只使用临时本地服务和数据库；顺序写入/独立召回为单客户端，服务集成另含3并发的混合负载探针。scale使用一个记忆worker，笔记worker独立，代理模型并发硬上限3。scale 固定175次顺序写入，无绕过死任务干预。recall 的满2048字节库是显式预填，用于隔离测量召回，不冒充自然写入质量。

保留旧失败报告。画像字段合写问题先用回归测试复现，再用通用原子字段约束与受控完整子句规范化修复。dream 对历史和当前信息的合法合并会改变 ID；此时只有来源证据和固定独立事实组同时满足，才算原事实保留，不能只凭 evidence 声称摘要正确。

公开列表提案的单项对象表示、完整快照中的重复旧值、以及私有上下文的实体/属性分词均有独立回归。修改的是通用表示准入与查询合取语义，未加入评测实体名特判；未知字段、未被原话支持的新值及其他owner的数据仍拒绝。


## 历史保真与故障恢复的补充验收

自然写入每轮的新事实检查不能代替历史保真检查。离线重放各轮快照，检查独立事实仍在
未被取代的记忆正文中；evidence 仅用于溯源，不算可召回正文：

```sh
python3 scripts/audit_memory_retention.py reports/prompt-redesign-current/scale.json \
  --output reports/prompt-redesign-current/retention.json
```

该工具使用预先固定的字面事实组。缩写、共用修饰语和合法改述可能导致未命中，必须保留
原始检查并另做语义抽查；不能把所有未命中都宣称为事实丢失，也不能仅凭 evidence 判为通过。
它分别记录首次提取缺失、无容量压力下的消失和存在容量压力但尚未证明淘汰合理的消失。

自然流因死任务中断时，保留原报告及 SQLite。需要观察之后的写入行为，可以显式恢复到
另一个输出目录/文件；该模式会取消复制库中的死任务，不改动记忆行：

```sh
python3 scripts/evaluate_memory_scale.py \
  --model-ready /tmp/session-current-model.json \
  --binary reports/prompt-redesign-current/service-under-test \
  --resume-report reports/prompt-redesign-current/scale.json --continue-after-dead \
  --output reports/prompt-redesign-current/scale-recovery.json
```

恢复报告必须同时展示原始中断位置、恢复后结果及 interventions，不计入无干预自然流通过率。
二进制和 fixture 哈希必须一致。runner 的 complete 仅表示各轨道进程结束，不代表轨道完成
计划轮数，更不代表断言通过。

`scripts/evaluate_reasoning_modes.py` 是独立的后台推理模式探针：相同提示词、输入和 token
预算，逐条比较两种请求参数，并记录实际 reasoning 字段。它不会修改生产推理配置；
请求 enable_thinking 成功不代表服务启用了该模式。探针必须与其他 NAS 实测串行运行。

本次交付各版本的汇总与未通过项见 `reports/prompt-redesign-final-report.md`。


## Dream 游标与全局访问统计回归

`tests/dream_cursor.rs` 覆盖公共对话来源、跨thread游标/身份隔离、两种分页上限、固定高水位、页提交与失败/重启恢复、清空及删除屏障、并发真实召回与Dream增量，以及0.7/0.3归一化分界和不重置年龄的容量竞争。
Schema 7→8迁移检查旧数据与计数保留、游标初始化和重开幂等性。全量本地测试使用 `--test-threads=4`。

真实模型 `scripts/evaluate_dream.py` 的公共上下文通过master-agent消息接口先写user/assistant，再触发uclaw维护；这是输入来源合同变更，不修改原有冲突/事实保留/升层Gold。
新增验收：公共游标提交、选中access_count=2（种子为1）、recall_count=0、访问时间仍为种子时间。
定向报告 `reports/dream-cursor-live.json`；历史大量写入与召回质量报告保持独立，不以本次小样本通过覆盖历史失败。

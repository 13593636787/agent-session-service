# `agent-session-service` 统一评测体系（四层分类架构）

本目录统一纳管 `agent-session-service` 的所有模块级专项评测集、端到端快速验证集、端到端全量基准集、防过拟合盲测集以及第三方记忆底座（如 `mem0`）对比执行器，支撑测试驱动开发（TDD）与外部平台公平对标。

---

## 一、目录分层结构

```text
evaluation/
├── modules/            # 1. 各模块专项测试集（前置过滤、A/B 路由、公共记忆、私有提取、Dream、笔记压缩、6 语分模块）
├── e2e_fast/           # 2. 快速验证全链路端到端测试集（44 题双模共享评测集、103 题公测 dev_fast、100 轮多 Agent 融合链路）
├── e2e_full/           # 3. 全量全链路端到端测试集（300 轮多 Agent 长程并发链路、6 语 600 轮连续对话、三大公测集全量清单）
├── anti_overfit/       # 4. 防过拟合盲测验证集（三大公测集零重合盲测清单、60 条穿透前置过滤语义负例集）
├── ass_bench.py        # 独立统一 Benchmark 评测总引擎 CLI（单入口统一调度四大公测集 + 共享集 + 395 门禁，支持断点续跑与自动出报告）
├── runners/            # 统一评测适配器与第三方对比 Harness（含 LoCoMo / LongMemEval / PrefEval / PersonalMem 加载评分器、A36-A37 链路与提示词契约检查）
└── results/            # 当前版本端侧 Qwen3.5-4B (4096) 与云端 deepseek-flash (无上限) 权威基线汇总 JSON
```

---

## 二、四层测试集明细与用途

### 1. 各模块专项测试集（`evaluation/modules/`）
| 文件 / 目录 | 规模 | 考核目标与执行方式 |
| :--- | ---: | :--- |
| `prefilter_and_routing_395.json` | 395 条 | 公共前置过滤（124）、私有前置过滤（127）、记忆召回跳过（120）、上下文跳过（8）、A/B 记忆与上下文路由（16），由 `cargo run --release --example module_gate_eval` 毫秒级离线验证 |
| `public_memory_120.jsonl` | 120 条 | 公共记忆 6 大类别新增/更新/删除/复合句与前置准入（接入 `cargo test --test public_memory_incremental`） |
| `private_memory_120.jsonl` | 120 条 | 私有记忆提取、准入、去重与删除契约（接入 `cargo test --test private_dream_policy_120`） |
| `dream_120.jsonl` | 120 条 | `autoDream` 冲突消解、合并与触发词扩写契约（接入 `cargo test --test private_dream_policy_120`） |
| `private_recall_policy_120.jsonl` | 120 条 | 私有记忆召回前置跳过策略（接入 `cargo test --test private_recall_policy_120`） |
| `private_recall_quality_60.jsonl` | 60 条 | 词面、零词面触发词、隐式指代上下文、时间锚点召回专项 |
| `notes_refine_100.json` / `notes_multicompress_130.json` | 100 / 130 轮 | 公共滚动笔记 200B 逐轮精炼与 4KB 多代压缩信息留存 |
| `multilingual_6lang/<lang>_modules.json` | 6 语种 | 中/英/德/意/法/西 6 语分模块专项基准 |

### 2. 快速验证的全链路端到端测试集（`evaluation/e2e_fast/`）
| 文件 | 规模 | 考核目标 |
| :--- | ---: | :--- |
| `shared_memory_suite_v1.jsonl` | 28 组对话 / 380 轮 / 44 题 | **核心跨平台共享基准**：覆盖多语连续隐式指代、强干扰独立提问、时序推理、多跳推理、零词面重合、单跳与局部撤销、对抗拒答、智能家居/AI NAS 共 8 大维度，支持 `constrained_4096` 与 `unconstrained` 双模式同台对比 `ass_memory`、`ass_fused` 与 `mem0` |
| `public_dev_fast_manifest.json` | 200 题 | 四大公测集日常改码快速回归清单（`LoCoMo` 80 题 + `LongMemEval` 11 题 + `PrefEval` 12 题 + `PersonalMem` 97 题） |
| `a36_a37_mock_chain_100.json` | 100 轮 | A36–A37 多 Agent（`master-agent` / `ha_agent` / `uclaw`）多 Socket 协同快速链路集 |

### 3. 全量测试的全链路端到端测试集（`evaluation/e2e_full/`）
| 文件 / 目录 | 规模 | 考核目标 |
| :--- | ---: | :--- |
| `public_benchmarks_manifest.json` | **937 题分层 / 10,486 题原始全集** | 四大权威公测集（`PrefEval 72/3000`、`PersonalMem 277/5000`、`LoCoMo 553/1986`、`LongMemEval_S 35/500`）完整端到端写入 + 召回对标配置 |
| `a36_a37_mock_chain_300.json` | 300 轮 + 100 探针 | A36–A37 多 Agent 300 轮长程并发压测、多代笔记压缩与跨租户隔离全链路集 |
| `multilingual_6lang/<lang>_e2e_100.json` | 6 × 100 轮 | 6 语种百轮多 Agent 连续对话端到端全链路集 |

### 4. 防过拟合盲测验证集（`evaluation/anti_overfit/`）
| 文件 | 规模 | 考核目标 |
| :--- | ---: | :--- |
| `public_holdout_manifest.json` | PrefEval 83.3% / PersonalMem 96.0%（366 题独立盲测包）/ LongMemEval 68.6% / LoCoMo 85.5% 留出集 | 与日常开发集及分层全量集 **0 样本/主题/用户画像重合** 的盲测留出清单，防止针对测试样本过拟合提示词或触发词 |
| `recall_passthrough_negative_60.jsonl` | 60 条 | 穿透前置过滤器的无答案语义负例集，确保检索层严守相关性底线、绝不强行凑数误召回 |

---

## 三、常用一键执行命令

### 0. 独立统一 Benchmark 总引擎（`evaluation/ass_bench.py`，推荐首选）

```bash
# 查看全仓评测套件目录与本地数据集就绪状态
python3 evaluation/ass_bench.py --list-suites

# 端侧 Qwen3.5-4B (4096 上下文安全切片) 运行四大全量公测集 (PrefEval + PersonalMem + LoCoMo + LongMemEval)
python3 evaluation/ass_bench.py --suite public_full --profile edge_4096 --tracks ass_memory ass_fused --run-tag v82_edge_full --parallel-samples 2

# 端侧快速回归 (public_fast) / 零重合防过拟合盲测 (public_holdout) / 395 条确定性模块门禁 (module_gate)
python3 evaluation/ass_bench.py --suite public_fast --profile edge_4096 --tracks ass_memory --run-tag dev_check
python3 evaluation/ass_bench.py --suite public_holdout --profile edge_4096 --tracks ass_memory --run-tag blind_check
python3 evaluation/ass_bench.py --suite module_gate

# 与第三方记忆架构 mem0 在相同模型与分片约束下同台对标（以 PersonalMem 为例）
python3 evaluation/ass_bench.py --suite public_full --benchmarks personalmem --profile edge_4096 --tracks ass_memory mem0 --run-tag personalmem_vs_mem0
```

```bash
# 1. 全量 Rust 单元与集成测试 + 提示词契约校验（离线零模型依赖）
cargo test --locked -- --test-threads=4
python3 evaluation/runners/test_prompt_contracts.py

# 2. 395 条确定性模块门禁（前置过滤 + 跳过策略 + A/B 分支路由，毫秒级）
cargo run --release --locked --example module_gate_eval < evaluation/modules/prefilter_and_routing_395.json

# 3. 统一共享评测集双模式端到端对比（ass_memory vs ass_fused vs mem0）
python3 evaluation/runners/run_shared_benchmark.py --mode constrained_4096 --tag dev_check
python3 evaluation/runners/run_shared_benchmark.py --mode unconstrained --tag cloud_check

# 4. 三大公测集（PrefEval / LongMemEval / LoCoMo）快速集、盲测抽检与云端无上限全量对比
python3 evaluation/runners/public_benchmarks/runner_dev_fast.py --run-tag dev_check --mode dev_fast
python3 evaluation/runners/public_benchmarks/runner_dev_fast.py --run-tag blind_check --mode held_out_spot
python3 evaluation/runners/public_benchmarks/runner_cloud_unconstrained.py --run-tag cloud_full --benchmarks prefeval longmemeval locomo

# 5. A36-A37 多 Agent 真并发融合链路端到端验证（100 轮快速集 / 300 轮全量集）
python3 evaluation/runners/run_a36_a37_e2e.py --fixture evaluation/e2e_fast/a36_a37_mock_chain_100.json
python3 evaluation/runners/run_a36_a37_e2e.py --fixture evaluation/e2e_full/a36_a37_mock_chain_300.json
```

# 公开记忆基准：环境、执行与结果复核

## 1. 已实现的范围

`scripts/setup_public_bench.py` 下载固定版本的数据与作者评分代码；`scripts/run_public_bench.py` 通过实际 UDS API 写入历史、等待异步维护、恢复快照并召回、调用固定回答器、保存逐题结果。`scripts/report_public_bench.py` 根据实际完成量生成报告。

当前接入 LongMemEval V1 cleaned S 和 LoCoMo。MemoryAgentBench、Mem0 对照、公共笔记轨与双写 Dream 轨尚未接入，不能从当前结果推断它们已完成。

测试使用独立本地服务及 SQLite；NAS 仅提供端侧 Qwen3.5-4B 推理。维护 worker 固定 1，写入、召回、回答串行；底层代理最多 3 个在途请求，避免取消调用尚未退出时超过用户的 4 并发限制。不同 benchmark runner 通过文件锁互斥。

## 2. 固定来源

完整 URL、commit、dataset revision、文件 SHA-256 见 `scripts/public_bench/sources.lock.json`。

| 数据 | 锁定范围 | 实际大小 |
|---|---|---|
| LongMemEval_S | cleaned revision `98d7416c24c778c2fee6e6f3006e7a073259d48f` | 500 题，23,867 个会话，246,750 条消息 |
| LoCoMo | 作者仓库 commit `3eb6f2c585f5e1699204e3c3bdf7adc5c28cb376` | 10 个对话，5,882 条发言，1,986 题 |

下载均进入被 Git 忽略的 `data/benchmarks/`。LongMemEval 为 MIT；LoCoMo 仓库附带 CC-BY-NC-4.0，原许可证保留在本地下载目录；不将数据、作者评分源码或模型输出打包进产品。评分依赖在 `data/benchmarks/python/`，不会修改系统 Python。时间回放工具只用于评测子进程，不是服务生产依赖。

## 3. 搭建环境

以下命令均在独立 `agent-session-service` 仓库根执行。需要 Python 3.10、Rust、C 编译器和 make；Python 无 pip 时，脚本在本地数据目录引导 pip。

```bash
python3 scripts/setup_public_bench.py --mirror
cargo build --release --locked
python3 -m unittest discover -s scripts -p 'test_*.py'
```

`--mirror` 只改变 Hugging Face 下载域名，revision 与内容 SHA-256 不变；可直连时省略。

模型代理使用已有 NAS 环境配置。`HA_ENV_FILE` 由运行环境指定为真实的本地 `.env.local` 路径，不能将其内容写进报告。

终端一：

```bash
umask 077
mkdir -p reports/public-bench data
python3 scripts/model_proxy.py \
  --env-file "${HA_ENV_FILE:?set the local NAS environment file path}" \
  --socket /tmp/session-public-bench-model.sock \
  --ready-file /tmp/session-public-bench-model.json \
  --known-hosts data/public-bench-known-hosts \
  --timeout 120
```

## 4. 执行与续跑

终端二，先跑完整历史 pilot。LoCoMo 选第一组完整对话的所有题；LongMemEval 每类选源文件顺序前两题，共 12 题，不按答案或模型结果挑样本。

```bash
python3 scripts/run_public_bench.py \
  --dataset both --suite pilot \
  --model-ready /tmp/session-public-bench-model.json \
  --output reports/public-bench/pilot
```

只跑一个独立历史可使用 `--dataset longmemeval --sample-id e47becba`。它仍写入该题的全部历史，不能称为完成 500 题。

全量：

```bash
python3 scripts/run_public_bench.py \
  --dataset both --suite full \
  --model-ready /tmp/session-public-bench-model.json \
  --output reports/public-bench/full
```

重复同一命令可续跑。manifest 锁定选定样本、数据、服务二进制、生产源码、提示词、评测器及配置；变更后必须使用新的输出目录。已完成事件使用确定性 message ID，遇到中断不会生成新的重复消息。恢复时先在原维护时刻排空未完成任务，再推进源事件时间。

全量命令可以追加 `--reuse-run reports/public-bench/pilot` 复用已完成的 pilot。只有生产实现、评测器、数据哈希、回答提示词及配置完全相同的样本才允许复用，并校验维护快照哈希与答案数量；不会混用优化前后的结果。`scripts/run_public_bench_batch.py` 可等待已启动的单样本结束，再串行运行 both/pilot 与 both/full，状态写入 `batch-state.json`。批处理遇到失败停止并保留检查点，不会自动跳过失败历史。

批处理默认最多运行 7 天（`--max-wall-seconds` 可显式设置）；到限向当前 runner 发送中断信号，保留检查点并标记 `budget_exhausted`。这不是全量完成状态，报告须显示实际覆盖。总运行预算包含等待前置任务的时间，单消息仍受 360 秒维护上限约束。

`Ctrl-C` 会结束当前本地服务并保留检查点。进程异常退出的任务会在下次启动恢复；不得修改数据库把失败任务手工标成成功。当前运行的真实状态在 `run-state.json`，单个样本进度在 `samples/*/progress.json`。

```bash
python3 scripts/report_public_bench.py reports/public-bench/full
```

输出 `REPORT.md`、`summary.json` 和 LongMemEval 上游可接受的 `*-hypotheses.jsonl`。报告可在运行中生成，未完成样本没有伪造的最终分数。完整运行可能需要数日，按 pilot 实际每消息维护耗时估算；只完成环境安装不能算测试完成。

无需模型的全量原始历史证据检索审计可独立执行：

```bash
python3 scripts/audit_public_bench_retrieval.py \
  --output reports/public-bench/raw-bm25-audit
```

它只评估 BM25 返回块是否覆盖来源标注，不是服务三层记忆评分。LoCoMo 的证据单位为 dialogue ID，LongMemEval 为 session ID；两者不能直接横向比较，也不能把 session 命中等同于找回正确事实。可回答与弃答题分别汇总。

## 5. 数据适配与可比性

### LongMemEval

- history 视图只读取原始 session ID、日期、role、content。`question`、`answer`、`has_answer`、`answer_session_ids` 不进入写入器。
- 保留源文件 session 顺序。源数据有同日时间逆序；测试不排序、不删除，排空任务后回放该 session 的原始时间，报告逆序次数。
- 连续 assistant 消息属于同一轮，只有最后一条 final。源数据缺少 user 或 final assistant 时插入不包含事实的归档边界消息，单独计数。
- 长消息按 UTF-8 边界无损分片；空消息用固定占位文本，并记录适配。若逻辑轮次总长仍超过服务 64KB，则该样本计为 `unsupported`，保留在总分母。当前有一例约 76KB 的 user 消息触发该限制。
- 不使用 oracle history；实际支持的 499 题必须完整写入全部干扰会话。

### LoCoMo

- 数据中的两个说话者都是人，不能把其中一人的话冒充 AI 回复，也不能把两个人合成一个 owner 画像。
- 固定每 4 条原始发言组成一个归档块，保留说话者、源 `dia_id`、日期和正文；块最多 8KB，长文本无损分片。服务 user 消息承载历史引用，assistant 仅提供无事实的归档结束标记。
- 只使用源文件已有 `blip_caption/query/img_url` 元信息，不额外生成图像描述。当前为文本适配评测，不声称多模态能力。
- 现有私有记忆准入面向用户及持续事项，可能过滤第三方历史引用。这是当前产品对双人对话归档能力的限制，不能通过偷偷更换角色或提示词抬高成绩。

## 6. 时间、异步队列与查询隔离

使用固定 commit 的 libfaketime 对本地测试 daemon 的 wall clock 注入历史时间，不修改主机/NAS 时钟，不修改生产 API。`FAKETIME_DONT_FAKE_MONOTONIC=1` 保持真实超时和耗时；以持续前进的相对 offset 防止重试退避被冻结。无时区的源日期统一解释为 UTC，同时设置服务检索时区为 UTC，此项属于显式评测配置差异。

每条消息写入后等待正常任务、dead pending/retrying 全部收敛；review 状态计为维护失败，保留错误。维护等待上限 360 秒，超时停止并保存检查点，不跳过当前消息。初次写入检查 SQL 时间戳，验证 Rust 进程的时钟确实被注入。

导入结束使用 SQLite backup 获取一致性快照。每道题查询前停止 daemon、恢复同一快照、设置问题日期、重启；检索耗时不含启动/快照时间，包含 UDS 请求。查询使用新的固定 query thread，不利用 Gold 选择历史 thread；private memory 仍跨 thread。

## 7. 回答与评分

| 方案 | 实际给回答器的证据 |
|---|---|
| service | 私有记忆接口实际 profile + memories，含正文及服务记录时间 |
| bm25 | 原始历史英文词级 BM25，k1=1.2、b=0.75，正文总预算 4096 bytes |
| recent | 最新完整原始消息，在 4096 bytes 内逆向收集后按时间顺序组装 |
| none | 无证据 |

四组使用相同端侧回答模型、固定 prompt、temperature=0、最多 256 输出 tokens。问题只在写入结束后使用，回答不写回服务。

LoCoMo 使用锁定上游 `evaluation.py` 的函数 AST，不改评分公式。只加载必要 F1 函数，避免引入不参与该评分的 BERTScore/torch。category 5 按上游弃答规则；另列 category 1–4，避免全弃答产生误导性的混合均分。上游在缺少检索标注时返回的 recall=1 不作为实测召回率。

LongMemEval 需要独立语义裁判。目前未配置该裁判，输出官方输入格式的 hypothesis 文件，报告仅标明机械 EM/token F1 代理指标，绝不使用端侧 4B 自评冒充官方准确率。不得直接与论文中的不同模型、预算和协议百分比做排名。

## 8. 结果用途

逐事件状态能定位接口失败、无记忆写入、维护重试、层容量及冷项变化；逐题记录能区分空证据、召回降级、回答失败和词面失配。当前主轨没有 Master 公共对话双写，不能据此声称验证了公共游标驱动的 Dream 提升能力。满 2KB 的召回延迟只能从实际达到该容量的样本得出，空库的毫秒响应不能代替容量压测。

运行产物、原始数据、模型回答和数据库全部留在忽略目录，仓库只保存可复用脚本、锁文件、规范与测试。

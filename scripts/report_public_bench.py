#!/usr/bin/env python3
"""Generate an honest coverage/quality/latency report from checkpointed runs."""
import argparse
from collections import Counter
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT/'data/benchmarks/python'))
from run_public_bench import summarize, rows


def generate(run):
    result = summarize(run)
    state_path = run/'run-state.json'
    state = json.loads(state_path.read_text()) if state_path.exists() else {"status": "unknown"}
    lines = ["# 公开记忆基准实测报告", "", f"运行状态：`{state['status']}`。范围仅限本目录 manifest 中列出的样本。",
             "", "使用当前服务二进制及原提示词，active 上限 2048 bytes；端侧模型维护并回答，单 worker 顺序回放。",
             "LoCoMo 采用保留双人主体的历史文本适配；图像只使用源数据已提供的文字元信息。结果不等同于官方排行榜。",
             "LongMemEval 未配置独立裁判：机械 token F1 仅用于诊断，不能解释为官方准确率。", "",
             "## 实际覆盖与维护状态", "",
             "| 数据集 / 样本 | 状态 | 写入事件 / 计划 | 来源发言 | 维护时间(s) | 人工复核任务 | 三层正文 bytes |",
             "|---|---|---:|---:|---:|---:|---|"]
    maintenance = {}
    for sample in result['samples']:
        tiers = sample.get('state', {}).get('tiers', {})
        review = sample.get('state', {}).get('dead', {}).get('review', 0)
        maintenance[(sample['dataset'], sample['sample_id'])] = review
        lines.append(f"| {sample['dataset']} / {sample['sample_id']} | {sample['status']} | "
            f"{sample.get('next_event',0)} / {sample.get('events_total','—')} | {sample.get('source_ids','—')} | "
            f"{sample.get('ingestion_seconds',0):.1f} | {review} | "
            + ', '.join(f"{k}: {v['bytes']}" for k,v in tiers.items()) + ' |')
    lines += ["", "人工复核任务没有被自动丢弃或手工修复；这些历史的维护并未完全成功，即使随后读取接口返回 200。",
              "写入事件包含适配所需的合成关闭消息；不等于原始发言数量。", "", "## 问答结果", "",
              "| 数据集 / 方案 | 已测题数 | 指标 | 均值 | LoCoMo 可回答类 1–4 | 技术失败 | 召回 p50 / p95 / max(ms) |",
              "|---|---:|---|---:|---|---:|---|"]
    for name, value in result['questions_by_track'].items():
        latency = value['retrieval_latency']
        timing = ' / '.join(str(latency.get(k,'—')) for k in ['p50_ms','p95_ms','max_ms'])
        answerable = value.get('answerable_categories_1_to_4')
        a = f"{answerable['mean']:.4f} (n={answerable['n']})" if answerable else '—'
        lines.append(f"| {name} | {value['answered']} | {value['metric']} | {value['mean']:.4f} | {a} | {value['failures']} | {timing} |")
    lines += ["", "LoCoMo category 5 使用上游弃答规则，单列可回答类避免‘全部弃答’掩盖事实问答缺失。",
              "无记忆、近期窗口和 BM25 使用相同回答模型、提示词和输出上限。BM25/近期窗口正文预算为 4096 bytes；服务采用自身 profile + top5 的原生输出预算，不能视为完全等预算比较。",
              "召回耗时包含本地 UDS 往返，不包含回答器生成；空记忆的快速响应不能证明满 2KB 召回也达标。", "",
              "## 失败、降级与诊断边界", ""]
    for dataset, paired in result.get('paired_service_minus_bm25', {}).items():
        lines.append(f"- `{dataset}` 的 service − BM25 配对差值：`{json.dumps(paired, ensure_ascii=False)}`。单个独立历史不生成置信区间。")
    answers = rows(run/'answers.jsonl')
    for track in sorted({r['track'] for r in answers}):
        selected = [r for r in answers if r['track'] == track]
        degraded = sum(r.get('recall', {}).get('degraded', False) for r in selected)
        skipped = sum(r.get('recall', {}).get('retrieval_required') is False for r in selected)
        impacted = sum(maintenance.get((r['dataset'],r['sample_id']),0)>0 for r in selected) if track=='service' else 0
        lines.append(f"- `{track}`：{len(selected)} 条结果，空证据 {sum(not r.get('evidence') for r in selected)} 条；策略跳过检索 {skipped} 条；召回降级 {degraded} 条；来自维护未完全成功历史的服务结果 {impacted} 条。")
    errors = Counter()
    for sample in result['samples']:
        errors.update(sample.get('state', {}).get('errors', {}))
    lines.append('- 已记录的维护错误：`' + json.dumps(dict(errors), ensure_ascii=False) + '`。')
    lines += ["", "仅凭当前问答得分不能区分提取丢失与语义误判；需结合每事件 ingestion.jsonl、SQLite 快照和 service.log 定位。",
              "完整历史导入结束前不产生该样本问答分数；未运行样本不计作已完成。单对话 pilot 不提供总体水平或排行榜名次。",
              "", "## 可复核产物", "", "- manifest.json：来源、源码、二进制哈希和选定样本。",
              "- answers.jsonl：每题每方案的实际证据、原始回答、耗时、评分和错误。",
              "- samples/*/history.json：仅历史的确定性输入投影及原始来源定位。",
              "- samples/*/ingestion.jsonl：逐消息维护、层容量、队列终态及错误。",
              "- samples/*/maintained.sqlite：召回前基准快照；每题恢复它，避免召回计数互相污染。",
              "- longmemeval-*-hypotheses.jsonl：待交给锁定的上游独立裁判评分。", ""]
    (run/'REPORT.md').write_text('\n'.join(lines))
    return result


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('run', type=Path)
    a = p.parse_args()
    result = generate(a.run.resolve())
    print(json.dumps({'report': str(a.run/'REPORT.md'), 'tracks': list(result['questions_by_track'])}))

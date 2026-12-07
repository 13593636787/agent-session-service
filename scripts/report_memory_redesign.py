#!/usr/bin/env python3
"""Report observed quality separately from capacity invariants and latency claims."""
import argparse
import json
from pathlib import Path
from evaluate_live import stats


def generate(directory):
    records={p.stem:json.loads(p.read_text()) for p in directory.glob('*.json') if p.stem in ['public','dream','dream_holdout','recall','scale']}
    rescored=directory/'scale-rescored.json'
    if rescored.exists(): records['scale']=json.loads(rescored.read_text())
    lines=['# 记忆维护与召回评测报告','',
        '所有数据为合成输入；NAS仅提供端侧模型调用，服务和SQLite在本地临时目录运行。轨道串行，客户端并发1，模型代理硬上限3。',
        'active硬限制2048 UTF-8字节（含每条换行）；profile最多5条，outdated最多10240字节。', '',
        '| 轨道 | 通过/执行 | 边界 |','|---|---:|---|']
    for key in ['public','dream','dream_holdout']:
        if key in records:
            r=records[key];rows=r['cases']
            lines.append(f"| {key} | {sum(bool(x['passed']) for x in rows)}/{len(rows)} | {'自然API写入' if key=='public' else '合成前置记忆，真实模型维护'} |")
    if 'scale' in records:
        r=records['scale'];rows=r['cases']
        lines.append(f"| 自然批量写入 | {sum(bool(x['passed']) for x in rows)}/{len(rows)} | 计划{r['planned_turns']}轮；memory_seeding={r['memory_seeding']} |")
        recalls=r['recalls'];lines.append(f"| 自然库召回 | {sum(bool(x['correct']) for x in recalls)}/{len(recalls)} | 包括负例、实际降层后的冷召回 |")
    if 'recall' in records:
        r=records['recall'];m=r['metrics']['all']
        lines.append(f"| 满2048字节召回 | {m['exact']}/{m['samples']} | 未降级正确{m['correct_non_degraded']}；降级{m['degraded']}；HTTP错误{m['http_errors']} |")
        lines+=['','## 延迟与质量','',f"满窗API：precision={m['precision']}，recall={m['recall']}；p50={m['latency_all'].get('p50_ms')}ms，p95={m['latency_all'].get('p95_ms')}ms，max={m['latency_all'].get('max_ms')}ms。"]
        lines.append(f"额外冷召回 {sum(x['actual']==x['expected'] and x['promoted'] and not x['degraded'] for x in r['cold_samples'])}/{len(r['cold_samples'])}；原始完整候选模型调用 {r.get('raw_correct',0)}/{len(r['raw_samples'])}（无2秒前台期限，不合并进API延迟）。")
    if 'scale' in records:
        r=records['scale'];rows=r['cases'];recalls=r['recalls']
        lines+=['',f"自然召回延迟：`{json.dumps(stats([x['elapsed_ms'] for x in recalls]))}`；降级{sum(bool(x['degraded']) for x in recalls)}次。",
          '自然写入各层峰值：'+', '.join(f"{tier}={max((x['bytes'][tier] for x in rows),default=0)} bytes" for tier in ['profile','active','outdated'])+'。',
          f"观测到降层{sum(len(t['demoted']) for t in r['transitions'])}次、移除{sum(len(t['removed']) for t in r['transitions'])}次；这些计数不是独立语义正确率。",
          f"执行完整={r.get('completed',False)}；人工干预次数={len(r.get('interventions',[]))}；阻塞流={r.get('blocked_streams',[])}。"]
    if 'scale' in records and records['scale'].get('evaluation_corrections'):
        lines+=['',f"整条降层导致分层容量先溢出的评测误报已基于同一批原始状态重算{len(records['scale']['evaluation_corrections'])}项；Gold输入及语义检查未变，原始scale.json及退出码仍保留。详见scale-rescored.json的evaluation_corrections。"]
    lines+=['','## 未通过项','']
    failures=[]
    for key,r in records.items():
        for row in r.get('cases',[]):
            if not row['passed']:failures.append(f"- {key}/{row['id']}：{', '.join(k for k,v in row.get('checks',{}).items() if not v) or 'expected output mismatch'}")
        for row in r.get('recalls',r.get('samples',[])):
            if not row.get('correct',False):failures.append(f"- {key}/{row['id']}：召回结果未命中固定Gold")
    manifest=directory/'manifest.json'
    if manifest.exists():
        run=json.loads(manifest.read_text())
        if not run.get('complete'): failures.append('- 整组评测尚未完成')
        failures.extend(f"- 轨道 {r['track']} 退出码 {r['exit_code']}" for r in run['results'] if r['exit_code'])
    lines+=failures or ['本报告所载已执行样例无未通过项；以轨道执行数和complete状态判断是否跑完。']
    lines+=['','## 可复现性与限制','',
      '- 本地回归覆盖分离路由/落库、200次容量压力、并发访问统计、迁移、非法模型输出、两秒超时和混合回退，见tests/memory_redesign_v2.rs。',
      '- model等待与请求总预算默认均为2000ms，配置值严格生效。此次延迟是开发机经代理到NAS模型的样本观测，不是生产混合负载SLA。',
      '- 混合回退是词面检索，纯语义改述可能漏召回；必须与模型成功召回分开统计。',
      '- dream正例/保护负例有限，双模型复核不能证明语义错误概率为零；不能用容量通过替代事实保真。',
      '- 日常笔记未纳入本次记忆专项；此前人工审计发现的摘要新增实体问题不能标为已修复。',
      '- 二进制与源码指纹见manifest.json或source-manifest.json；每条JSON保留检查项与响应。历史失败报告应保留，禁止以新结果覆盖失败事实。','']
    return '\n'.join(lines)

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('directory',type=Path);p.add_argument('--output',type=Path,required=True)
    a=p.parse_args();a.output.write_text(generate(a.directory))

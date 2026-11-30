#!/usr/bin/env python3
"""Summarize the exact immutable run, preserving failures and seeded boundaries."""
import argparse
import hashlib
import json
from pathlib import Path
import re
from evaluate_live import ROOT

TRACKS = ['extraction','dream','dream_holdout','dream_merge','scale','public','recall','context','notes','quality','service']
LABELS = {'extraction':'统一私有提取专项','dream':'Dream 冲突/升层','dream_holdout':'Dream 独立保留集',
          'dream_merge':'Dream 同层/跨层合并','scale':'175轮自然写入','public':'公共记忆','recall':'满2KB私有召回',
          'context':'私有上下文检索','notes':'重复笔记压缩','quality':'分层/笔记综合','service':'服务集成'}


def rows_of(track, record):
    if track=='service':return record.get('service',{}).get('cases',[])
    return record.get('cases', record.get('samples',[]))


def generate(directory):
    manifest=json.loads((directory/'manifest.json').read_text())
    records={track:json.loads((directory/(track+'.json')).read_text()) for track in TRACKS if (directory/(track+'.json')).exists()}
    test_log=directory/'regression.log'
    tests=(test_log if test_log.exists() else ROOT/'reports/prompt-redesign-regression.log').read_text()
    count=sum(int(n) for n in re.findall(r'test result: ok\. (\d+) passed',tests))
    lines=['# 提示词与统一记忆维护评测报告','',
           '本报告只使用本目录的本次实测，不复用早期版本通过数。所有输入为合成数据；本地临时服务/SQLite通过当前NAS模型完成推理，没有部署或修改NAS服务。',
           '轨道串行；顺序写入和独立召回客户端并发1，服务混合负载探针并发3，代理并发硬上限3。active上限2048 UTF-8字节（含分隔换行）；profile最多5条；outdated上限10240字节。',
           '',f"- 完整运行结束：`{manifest.get('complete',False)}`。",f"- 被测二进制 SHA-256：`{manifest['binary_sha256']}`。",
           f'- Rust回归：{count}项通过；具体退出结果见独立验证日志。Python、fmt、clippy、release构建也必须分别检查。',
           '- 快照、原始指标与日志保存在同目录，源文件/提示词/配置/用例校验和见manifest.json。','',
           '## 实测结果','', '| 轨道 | 通过 / 已执行 | 边界 |','|---|---:|---|']
    failures=[]
    exits={r['track']:r['exit_code'] for r in manifest['results']}
    for track in TRACKS:
        if track not in records:
            lines.append(f'| {LABELS[track]} | 未完成 | 不计通过 |');continue
        r=records[track];rows=rows_of(track,r)
        correct=lambda row: bool(row.get('passed',row.get('correct',False)))
        boundary='自然API写入'
        if track in ['dream','dream_holdout','dream_merge','recall','context','notes','quality']:boundary='显式合成前置状态，不冒充自然写入'
        if track=='scale':boundary+=f"；计划{r.get('planned_turns')}，完整={r.get('completed')}，干预={len(r.get('interventions',[]))}"
        lines.append(f'| {LABELS[track]} | {sum(correct(row) for row in rows)} / {len(rows)} | {boundary} |')
        for row in rows:
            if not correct(row):
                failed=[k for k,v in row.get('checks',{}).items() if v is False]
                failures.append(f"- {track}/{row.get('id','unnamed')}：{', '.join(failed) or '未满足固定预期'}。")
        if exits.get(track):failures.append(f'- {track} 退出码：{exits[track]}。')
    if 'scale' in records:
        r=records['scale'];metrics=r['metrics'];recall=metrics['recall']
        lines+=['','## 自然写入与分层','',
                f"写入逐项检查：`{json.dumps({k:v for k,v in metrics.items() if k!='recall'},ensure_ascii=False)}`",'',
                f"实际降层{sum(len(t['demoted']) for t in r['transitions'])}次，移除{sum(len(t['removed']) for t in r['transitions'])}次；这些是行为计数，不单独证明语义正确。",
                f"自然库召回：{recall['end_to_end_correct']}/{recall['total']}端到端正确，precision={recall['precision']}，recall={recall['recall']}，负例误召回率={recall['negative_false_positive_rate']}，降级{recall['degraded']}。",
                f"异步维护耗时：`{json.dumps(r.get('maintenance_latency',{}))}`；不属于前台召回2秒预算。"]
    if 'recall' in records:
        r=records['recall'];m=r['metrics']['all']
        lines+=['','## 满2048字节召回','',
                f"准确集合{m['exact']}/{m['samples']}；precision={m['precision']}，recall={m['recall']}，负例误召回查询{m['false_positive_queries']}；降级{m['degraded']}，HTTP错误{m['http_errors']}。",
                f"全部API耗时：`{json.dumps(m['latency_all'])}`。",
                f"正确且未降级耗时：`{json.dumps(m['latency_correct_non_degraded'])}`。",
                f"回退耗时：`{json.dumps(m['latency_degraded'])}`。",
                '模型等待上限2000ms，API总预算默认2100ms；观测样本最大值不是生产SLA。超时返回完整active+outdated的BM25/衰减频次0.7/0.3混合结果，不能把回退当成模型成功。']
    if 'context' in records:lines+=['','私有上下文指标：`'+json.dumps(records['context'].get('metrics',{}),ensure_ascii=False)+'`。']
    lines+=['','## 未通过与限制','']+(failures or ['已执行样例未出现失败；完整性仍须检查上表及manifest状态。'])
    lines+=['',
      '- 固定词组/事实组是保真探针，不能替代开放域人工评审。程序及独立模型审核均不能保证任意语义零错误。',
      '- 画像识别仍依赖配置语法；dream采用相关候选和轮转复查，不在每轮穷举全库两两关系。',
      '- 冷层BM25及超时回退存在纯改述漏召回边界。升层后仍按统一score竞争，不保证每个预热项都留在active。',
      '- 容量/频次统计/超时的确定性回归独立于模型质量：200次压力写入、并发touch合并、满冷热窗超时、候选完整性见memory_redesign_v2测试。',
      '- 早期失败和修复原因保留在prompt-redesign-targeted、prompt-redesign-final、prompt-redesign-verified目录；评测口径修正见evaluation/README.md。',
      '- 本次所有提示词采用Role/Input/Responsibilities/Output/Examples；私有extract单次完成去重、精炼与冲突更新，事实审核不另生成方案。dream整理已存事实并独立判断冷记忆相关性。']
    return '\n'.join(lines)+'\n'

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('directory',type=Path);args=parser.parse_args()
    (args.directory/'REPORT.md').write_text(generate(args.directory))

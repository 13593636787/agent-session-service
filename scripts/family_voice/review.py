"""Render a human-review packet; it must never be used as model history."""
import json

from family_voice.corpus import turns


def render(history, probes, checks):
    lines = [f'# {history["history_id"]} 家庭对话审核稿', '',
             '候选黄金集，待人工复核。本文件含答案与评判标准，禁止作为被测模型输入。', '',
             f'语言：{history["locale"]}；时区：{history["timezone"]}；分组：{history["split"]}。', '']
    last_session = None
    for number, (session, turn) in enumerate(turns(history), 1):
        if session['session_id'] != last_session:
            lines += [f'## {session["session_id"]} · {session["topic"]}', '']
            last_session = session['session_id']
        lines += [f'### {number}. {turn["turn_id"]}', '',
                  f'{turn["at"]} · {turn["speaker_id"]} · {turn["agent_id"]}', '',
                  f'用户：{turn["user"]}', '', f'助手：{turn["assistant"]}', '']
        if turn.get('tool_result'):
            lines += ['合成工具结果：`' + json.dumps(turn['tool_result'], ensure_ascii=False) + '`', '']
        for probe in (p for p in probes if p['history_id'] == history['history_id'] and p['after_turn'] == number):
            expected = probe['expected']
            refs = ', '.join(f'{r["turn_id"]}/{r["role"]}' for r in expected['evidence']) or '无正向证据'
            lines += [f'**检查 {probe["probe_id"]} · {probe["category"]} · {probe["review"]["status"]}**', '',
                      f'提问时间：{probe["query_at"]}；用户：{probe["speaker_id"]}；作用域：{probe["scope"]}。', '',
                      f'问题：{probe["query"]}', '', f'参考：{expected["reference_answer"]}', '',
                      f'应答类型：{expected["disposition"]}；证据：{refs}。', '',
                      '读取通道：' + ', '.join(probe['channels']) + '。', '',
                      f'人工标准：{expected["rubric"]}', '']
        for check in (c for c in checks if c['history_id'] == history['history_id'] and c['after_turn'] == number):
            lines += [f'**记忆检查 {check["check_id"]} · {check["agent_id"]}**', '',
                      '应保留：' + json.dumps(check['required_groups'], ensure_ascii=False), '',
                      '禁用词面断言（需结合否定人工复核）：' + json.dumps(check['forbidden_claims'], ensure_ascii=False), '']
    return '\n'.join(lines) + '\n'

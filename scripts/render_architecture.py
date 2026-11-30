#!/usr/bin/env python3
"""Generate the editable, dependency-free SVG architecture and offline HTML viewer.
Optional --png uses CairoSVG, with a CJK font available through fontconfig.
"""
from pathlib import Path
from html import escape
import argparse

ROOT = Path(__file__).resolve().parents[1] / 'docs'
W, H = 2400, 1970
C = dict(ink='#142b43', muted='#52657a', line='#ccd7e3', bg='#f3f6fa',
         blue='#2563ae', bluebg='#eaf2fc', teal='#087d78', tealbg='#e8f6f2',
         purple='#7352a3', purplebg='#f2edfa', amber='#a66412', amberbg='#fff4df',
         red='#ab4350', white='#ffffff')
parts = []


def rect(x, y, w, h, fill='white', stroke=None, radius=20):
    parts.append(f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{radius}" fill="{C.get(fill,fill)}"'
                 + (f' stroke="{C.get(stroke,stroke)}" stroke-width="1.5"' if stroke else '') + '/>')


def text(x, y, value, size=23, color='ink', weight=400, anchor='start'):
    parts.append(f'<text x="{x}" y="{y}" font-size="{size}" fill="{C.get(color,color)}" font-weight="{weight}" text-anchor="{anchor}">{escape(value)}</text>')


def line(d, color='line', arrow=False, dashed=False, width=2.5):
    parts.append(f'<path d="{d}" fill="none" stroke="{C.get(color,color)}" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round"'
                 + (f' marker-end="url(#arrow-{color})"' if arrow else '')
                 + (' stroke-dasharray="7 7"' if dashed else '') + '/>')


def tag(x, y, w, label, color):
    rect(x, y, w, 34, color+'bg', radius=10)
    text(x+w/2, y+24, label, 18, color, 600, 'middle')


def panel(x, y, w, h, number, heading, color, caption):
    rect(x, y, w, h, 'white', 'line', 26)
    rect(x+22, y+22, 46, 42, color, radius=13)
    text(x+45, y+51, number, 23, 'white', 600, 'middle')
    text(x+85, y+51, heading, 30, weight=600)
    text(x+w-24, y+50, caption, 20, 'muted', anchor='end')


def node(x, y, w, h, title, detail, color='blue', badge=None):
    rect(x,y,w,h,color+'bg',radius=17)
    rect(x,y+19,4,h-38,color,radius=2)
    text(x+22,y+40,title,25,color,600)
    for i,label in enumerate(detail):
        text(x+22,y+77+i*32,label,21)
    if badge:
        text(x+w-18,y+35,badge,18,color,anchor='end')


def build():
    parts.clear()
    parts.append(f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}" role="img" aria-labelledby="arch-title arch-desc">')
    parts.append('<title id="arch-title">agent-session-service：上下文与三层记忆全生命周期架构</title>')
    parts.append('<desc id="arch-desc">可信UDS入口保存消息并排队。左侧公共上下文双阶段笔记与私有跨天SQL召回；右侧公共六类记忆和profile、active、outdated三层。Dream通过公共原话游标进行合并、冲突复核和冷项升级。时间衰退评分管理容量；BM25筛冷候选，模型失败时与衰退分按0.7和0.3融合召回。所有语义角色共用端侧Qwen3.5-4B，SQLite保存状态。</desc>')
    parts.append('<defs>')
    for key in ['line','blue','teal','purple','amber','muted']:
        parts.append(f'<marker id="arrow-{key}" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 Z" fill="{C[key]}"/></marker>')
    parts.append('</defs><g font-family="Noto Sans SC,DejaVu Sans,Arial,sans-serif">')
    rect(0,0,W,H,'bg',radius=0)
    rect(60,48,7,84,'teal',radius=3)
    text(88,88,'agent-session-service',48,weight=600)
    text(88,128,'从对话到记忆，再回到下一次对话',28,'muted')
    tag(1700,57,280,'HTTP / JSON over UDS','blue')
    tag(2000,57,340,'端侧 Qwen3.5-4B','purple')
    text(2340,128,'上下文保留过程 · 记忆沉淀事实 · 程序控制边界',22,'muted',anchor='end')

    # Entry rail: trust, persistence and event admission precede every subsystem.
    rect(60,170,2280,118,'ink',radius=24)
    for x,title,detail in [(90,'Master · HA · UClaw','各 Agent 使用专属 UDS 入口'),
                           (600,'可信身份与隔离','owner / home / thread / agent'),
                           (1190,'原始消息 + 分区队列','owner / home / agent 公平调度'),
                           (1780,'user 优先 · final 兜底','已提取打标；工具轨迹仅记录')]:
        text(x,214,title,29,'white',600)
        text(x,254,detail,22,'#c4d6e9')
    for x in [511,1095,1685]:
        line(f'M{x},225 h48','line',True)
    line('M390,288 V324','blue',True)
    line('M1545,288 V324','teal',True)

    parts.append('<g id="context-region">')
    panel(60,324,660,1084,'01','上下文管理','blue','按 thread 隔离')
    node(84,408,612,132,'公共上下文',['master-agent：用户原话 / 澄清 / 统一回复',
                                   'owner + home + thread'],'blue')
    # Public note stages are ordered before append, not an after-write compactor.
    rect(84,554,612,200,'bluebg',radius=17)
    text(108,589,'异步日常笔记 · 两个角色顺序协作',25,'blue',600)
    rect(108,608,264,80,'white',radius=12)
    text(122,639,'① 旧笔记 >4KB 先压缩',20,weight=600)
    text(122,670,'压缩目标 ≤3KB（含标题）',19,'muted')
    line('M380,647 H401','blue',True)
    rect(414,608,258,80,'white',radius=12)
    text(428,639,'② 当前轮精炼后追加',20,weight=600)
    text(428,670,'过滤噪声 · 每轮 ≤200B',19,'muted')
    text(108,722,'读取：滚动笔记 + 最近 2 轮完整对话',24,'blue',600)
    text(108,781,'4KB 为压缩触发值；追加后硬上限 4297B',20,'muted')
    line('M84,808 H696','line')

    text(108,853,'私有上下文',28,'blue',600)
    text(108,888,'owner + home + thread + agent',21,'muted')
    node(84,909,612,112,'原始 user / assistant / tool',['recent：直接返回最近 N 个完整轮次'],'blue')
    line('M390,1021 V1045','blue',True)
    node(84,1053,612,112,'跨天精确检索 · search',['query + 最近 3 轮 → Qwen 日期 / 关键词计划'],'blue')
    line('M390,1165 V1187','blue',True)
    rect(84,1195,612,114,'bluebg',radius=17)
    text(108,1232,'程序日历定位 + 参数化 SQL 查询',25,'blue',600)
    text(108,1269,'“上周” 精确周范围  /  “上月5号” 精确日期',21)
    line('M390,1309 V1330','blue',True)
    text(390,1360,'命中消息 → 完整轮次 → 按时间排序',24,'blue',600,'middle')
    text(390,1390,'默认 ≤10 轮且 content ≤4KB；不截断整轮',20,'muted',anchor='middle')
    parts.append('</g>')

    parts.append('<g id="memory-region">')
    panel(750,324,1590,1084,'02','记忆管理','teal','跨 thread 复用 · 公私提取物理分离')
    rect(774,408,1542,171,'tealbg',radius=17)
    text(798,445,'公共记忆',28,'teal',600)
    text(960,444,'master-agent 唯一写者 · owner + home',22,'muted')
    labels=['设备别名映射','澄清默认','影视 / 音乐偏好','默认音量','语种偏好','回复风格']
    for i,label in enumerate(labels):
        x=798+i*249
        rect(x,463,226,39,'white',radius=10)
        text(x+113,490,label,21,'teal',500,'middle')
    text(798,535,'读取同类已有记忆 → Qwen 提取与更新 → schema / 证据校验 → 按类别原子提交',23)
    text(798,567,'零模型召回 → 为 HA grounding 提供名称 / 默认线索；仍须校验 catalog、权限与歧义',21,'teal')

    rect(774,600,1542,130,'purplebg',radius=17)
    text(798,639,'私有记忆提取',28,'purple',600)
    text(1028,638,'其他 agent · owner + home + agent',22,'muted')
    text(798,679,'当前消息 + 已有 profile / active → 一次精炼、去重、冲突更新或遗忘 → 证据审核 → 应用变更',23)
    text(798,710,'有界提案 · 不照抄长原文 · 记忆、user 标记与维护状态在提交时保持一致',21,'muted')
    line('M1540,730 V772','purple',True)
    text(1600,759,'进入分层维护',19,'purple')

    # Three persistent layers, with explicit directed movement rather than list-only boxes.
    node(800,782,420,184,'PROFILE · 稳定画像',['长期身份 / 稳定习惯 / 开放语义',
                                          'Dream 提案 + 稳定性证据审核',
                                          '≤5 条 · 合计 ≤4KB'],'purple')
    node(1330,782,420,184,'ACTIVE · 热记忆',['持续事项 / 偏好 / 约束',
                                        '精炼更新、冲突与合并',
                                        '≤2KB · 召回保留全部条目'],'teal')
    node(1860,782,420,184,'OUTDATED · 冷记忆',['暂冷事实 / 可能再次有用',
                                            '被替代旧项不进入候选',
                                            '≤10KB · 全局使用统计'],'amber')
    text(1275,825,'画像抽离',20,'purple',anchor='middle')
    line('M1321,842 H1231','purple',True)
    text(1805,825,'低分降层',20,'amber',anchor='middle')
    line('M1759,842 H1849','amber',True)
    text(1805,916,'相关升层',20,'teal',anchor='middle')
    line('M1849,934 H1759','teal',True)

    # Dream and deterministic capacity policy both operate on the shared layer state.
    line('M1450,966 V988 H1202 V995','purple',True,dashed=True)
    line('M1910,966 V995','amber',True,dashed=True)
    rect(800,1008,778,352,'purplebg',radius=18)
    text(824,1051,'Dream · 持续整理与冷记忆预热',28,'purple',600)
    for y,label in [(1094,'① 冷热事实合并；冲突复核后清理旧项'),
                    (1136,'② 公共原始问答：游标后消息分页读取'),
                    (1178,'③ BM25 冷候选 → Qwen 相关性 → 尝试升热'),
                    (1220,'④ 记忆 + 计数 + dream_cursor 原子提交')]:
        text(824,y,label,23)
    text(824,1260,'私有维护事件触发；新公共对话不自动向全 Agent 扇出',20,'muted')
    rect(824,1282,730,51,'white',radius=12)
    text(1189,1316,'Dream 选中：count +1，访问年龄保持不变',23,'purple',600,'middle')

    rect(1610,1008,680,352,'amberbg',radius=18)
    text(1634,1051,'衰退算法 · 程序确定性管理容量',27,'amber',600)
    text(1634,1096,'time_score = count × exp(−0.1 × days)',25,'ink',600)
    text(1634,1132,'count = access_count；days = 距最后访问的整天数',20,'muted')
    for y,label in [(1174,'新建：count =1；当天 days =0'),
                    (1214,'真实召回：count +1，刷新最后访问时间'),
                    (1254,'active 超 2KB → 最低分降入 outdated'),
                    (1294,'outdated 超 10KB → 最低分永久移除')]:
        text(1634,y,label,23)
    text(1634,1334,'跨层迁移不重置统计；无压力不按 7 天自动清空',20,'muted')
    text(800,1390,'升热后再次按 score 竞争容量；模型提案经过程序准入和事务提交，不能直接重写存储。',22,'muted')
    parts.append('</g>')

    # Public original dialogue, NOT a compressed daily note, supplies Dream relevance.
    line('M696,474 H735 V1134 H789','purple',True,dashed=True,width=2)
    parts.append('<text transform="translate(730,1008) rotate(-90)" font-size="17" fill="'+C['purple']+'">公共原始问答 → Dream 游标</text>')

    parts.append('<g id="recall-region">')
    panel(60,1440,2280,355,'03','私有记忆召回','teal','正常选择与降级检索 · 最多返回 5 条相关记忆')
    node(84,1524,300,138,'query + 最近 3 轮',['先过滤无需召回输入',
                                       'profile 直接加载'],'blue')
    line('M393,1592 H422','teal',True)
    node(432,1524,490,138,'候选 = 热层全量 + 冷层精选',['全部 active（≤2KB）',
                                               'outdated 按 BM25 取 top5'],'teal')
    line('M931,1592 H963','teal',True)
    node(974,1524,350,138,'Qwen 相关性选择',['返回 ≤5 个已有 ID',
                                          '模型等待预算 ≤2s'],'purple')
    line('M1333,1592 H1363','teal',True)
    node(1374,1524,310,138,'返回 profile + 记忆',['版本复核、过滤旧值',
                                               '实际命中才记录使用'],'teal')
    # Failed/invalid selection routes down and around output into the fallback panel.
    line('M1149,1662 V1710 H1707 V1624 H1727','amber',True,dashed=True)
    text(1370,1701,'超时 / 无效输出',20,'amber',anchor='middle')
    rect(1738,1524,578,187,'amberbg',radius=17)
    text(1760,1562,'降级：全量 active + outdated',25,'amber',600)
    text(1760,1602,'0.7 × norm(BM25) + 0.3 × norm(time_score)',22,weight=600)
    text(1760,1641,'仅有词面相关的条目参与 → top5',22)
    text(1760,1680,'norm(x)=x/max(x) · degraded=true',21,'muted')
    line('M1738,1542 H1693','amber',True)
    text(84,1754,'BM25：中文双字 / 拉丁词元，k1=1.2，b=0.75；只筛冷候选，不预裁 active。',22,'muted')
    text(2316,1754,'2s 为召回目标；默认私有记忆总预算 2100ms。',22,'muted',anchor='end')
    parts.append('</g>')

    rect(60,1827,2280,91,'ink',radius=22)
    text(88,1865,'SQLite WAL · 权威持久层',27,'white',600)
    text(88,1897,'原始消息 / 日常笔记 / 三层记忆 / 游标 / 访问统计 / 持久作业',22,'#c4d6e9')
    line('M1190,1845 V1900','#45617a',width=1.5)
    text(1230,1865,'同一个端侧 Qwen3.5-4B · 所有语义角色',27,'white',600)
    text(1230,1897,'提取 / 精炼 / 压缩 / 事实审核 / 相关性；无需云端模型或向量数据库',22,'#c4d6e9')
    text(60,1950,'图示：实线为主流程；虚线为异步引用或条件路径。公共 = 同 owner / home 跨 Agent；私有再隔离 agent。',20,'muted')
    text(2340,1950,'A36 / A37 · SERVICE ARCHITECTURE',18,'muted',anchor='end')
    parts.append('</g></svg>')
    return '\n'.join(parts)+'\n'


HTML = '''<!doctype html>
<html lang="zh-Hans"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>agent-session-service · 整体架构</title>
<style>
:root { color-scheme:light; font-family:system-ui,"Microsoft YaHei",sans-serif; color:#142b43; background:#f3f6fa; }
body { margin:0; } header { padding:16px 24px; display:flex; gap:12px; flex-wrap:wrap; align-items:center; border-bottom:1px solid #ccd7e3; background:white; }
h1 { font-size:20px; margin:0 auto 0 0; } nav { display:flex; gap:8px; flex-wrap:wrap; }
button,a { font:inherit; color:inherit; } button { border:1px solid #ccd7e3; background:white; padding:9px 14px; border-radius:9px; cursor:pointer; }
button:hover { background:#eaf2fc; } button[aria-pressed="true"] { background:#142b43; color:white; border-color:#142b43; }
button:focus-visible,a:focus-visible { outline:3px solid #2563ae; outline-offset:3px; }
main { padding:16px; } #viewport { overflow:auto; background:#f3f6fa; } #drawing { display:block; width:100%; height:auto; }
footer { padding:12px 24px 24px; display:flex; flex-wrap:wrap; gap:20px; font-size:14px; }
@media print { header,footer {display:none} main{padding:0} #viewport{overflow:visible} #drawing{width:100%!important} @page{size:A3 landscape;margin:5mm} }
</style></head><body>
<header><h1>agent-session-service · 整体架构</h1><nav aria-label="架构视图">
<button data-view="all" aria-pressed="true">总览</button><button data-view="context" aria-pressed="false">上下文管理</button>
<button data-view="memory" aria-pressed="false">三层记忆维护</button><button data-view="recall" aria-pressed="false">BM25 与召回</button>
<button id="zoom-out" aria-label="缩小">−</button><button id="zoom-in" aria-label="放大">＋</button><button id="fit">适应宽度</button>
</nav></header><main><div id="viewport">__SVG__</div></main>
<footer><a href="assets/architecture.svg" download>下载 SVG 矢量图</a><a href="assets/architecture.png" download>下载 PNG 高清图</a><a href="ARCHITECTURE_MAP.md">读图说明</a><a href="../README.md">文档入口</a><span id="status" role="status" aria-live="polite">总览 · 适应宽度</span></footer>
<script>
const drawing=document.querySelector('#viewport svg'); drawing.id='drawing';
const views={all:[0,0,2400,1970],context:[48,312,685,1108],memory:[743,312,1608,1108],recall:[48,1428,2304,378]};
const labels={all:'总览',context:'上下文管理',memory:'三层记忆维护',recall:'BM25 与召回'};
let active='all',zoom=1;
function update(){drawing.setAttribute('viewBox',views[active].join(' '));drawing.style.width=(100*zoom)+'%';drawing.removeAttribute('height');document.getElementById('status').textContent=labels[active]+' · '+Math.round(zoom*100)+'%';}
document.querySelectorAll('[data-view]').forEach(button=>button.addEventListener('click',()=>{active=button.dataset.view;zoom=1;document.querySelectorAll('[data-view]').forEach(b=>b.setAttribute('aria-pressed',String(b===button)));update();document.getElementById('viewport').scrollTo(0,0);}));
document.getElementById('zoom-in').addEventListener('click',()=>{zoom=Math.min(4,zoom+.25);update();});
document.getElementById('zoom-out').addEventListener('click',()=>{zoom=Math.max(1,zoom-.25);update();});
document.getElementById('fit').addEventListener('click',()=>{zoom=1;update();document.getElementById('viewport').scrollTo(0,0);});
update();
</script></body></html>
'''


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--png',action='store_true',help='Also rasterize with optional CairoSVG')
    args=parser.parse_args()
    svg=build()
    (ROOT/'assets').mkdir(exist_ok=True)
    (ROOT/'assets/architecture.svg').write_text(svg)
    (ROOT/'ARCHITECTURE.html').write_text(HTML.replace('__SVG__',svg))
    if args.png:
        import cairosvg
        cairosvg.svg2png(bytestring=svg.encode(),write_to=str(ROOT/'assets/architecture.png'),output_width=3000)
    print('Generated docs/assets/architecture.svg and docs/ARCHITECTURE.html'+(' and docs/assets/architecture.png' if args.png else ''))


if __name__=='__main__':
    main()

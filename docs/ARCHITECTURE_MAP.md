# agent-session-service 整体架构图

[打开可缩放架构图](ARCHITECTURE.html) · [SVG 矢量原图](assets/architecture.svg) · [PNG 高清图](assets/architecture.png)

![agent-session-service：上下文管理、三层记忆维护、BM25与时间衰退评分](assets/architecture.png)

## 读图顺序

1. **顶部：统一入口。** Master、HA、UClaw经各自UDS接入，验证身份后保存原始消息和持久队列；user优先提取，final完整轮次兜底。
2. **左侧：上下文。** 公共原话产生滚动笔记：旧笔记超4KB先压缩，再精炼当前轮并追加；私有原始轨迹支持最近N轮，以及“上周”“上月5号”等日历范围的完整轮次检索。
3. **右侧：记忆维护。** 公共六类记忆为HA grounding提供别名、默认与偏好。私有extract统一处理已有画像和热记忆，之后进入profile / active / outdated三层维护；Dream负责已有事实整理和基于公共原话的冷项预热。
4. **底部：记忆召回。** profile直接加载；全部active加BM25冷层top5交给Qwen选取。模型超时或输出无效时，在全量冷热记忆中做混合评分回退。返回前复核版本，实际命中才记录使用。

## 三个容易混淆的算法位置

| 位置 | 算法与数据 | 作用 |
|---|---|---|
| 正常前台召回 | 全部active＋outdated的BM25 top5 → Qwen | BM25找冷候选，不预裁active；模型选最多5条相关记忆 |
| 容量维护 | `time_score = access_count × exp(-0.1 × days_since_last_access)` | active超过2KB时最低分降冷；outdated超过10KB时最低分删除 |
| 超时/无效输出回退 | `0.7 × norm(BM25) + 0.3 × norm(time_score)` | 全量active/outdated中，先排除无词面相关项，再取top5；norm为除以本组最大值 |

Dream也用BM25缩小冷候选范围，但最终是否预热由Qwen结合游标后的公共原始问答判断。其候选预算与前台top5不同，详见[记忆架构](MEMORY_ARCHITECTURE.md)。

## 图中边界的准确含义

- **三层统计全局维护。** 初始access_count=1；真实召回增加计数并刷新访问时间；Dream选中仅增加计数，不重置年龄。升热后仍按容量评分竞争，可能重新降冷。
- **Dream输入不是笔记。** 使用同owner/home、游标之后的真实公共user/assistant消息，分页处理，游标和记忆原子提交。当前由私有维护事件触发。
- **KB按1024bytes计。** active=2048bytes；outdated=10240bytes。公共笔记4KB是压缩触发阈值，追加后的硬上限为4297bytes。
- **2秒是前台目标。** 私有记忆模型等待≤2000ms，默认总预算2100ms。图不表示后台提取、审核、压缩或Dream都在2秒内完成，实测见[报告](BENCHMARK_REPORT.md)。
- **公共按用户隔离。** 同owner/home跨agent共享；私有增加agent隔离；上下文再增加thread；记忆跨thread复用。
- **同一端侧模型、多种语义职责。** 所有语义角色可使用同一个Qwen3.5-4B；身份、日期、BM25、容量、计数和事务由程序负责。公共记忆只是grounding线索，不能替代设备catalog、权限或执行授权。

## 交付格式与维护

- `ARCHITECTURE.html`：离线自包含查看页，无网络请求；支持总览、分区聚焦和放大。SVG/PNG下载链接指向同包文件。
- `assets/architecture.svg`：可缩放、保留文字的矢量图，适合文档排版和后续编辑。
- `assets/architecture.png`：3000px宽高清图，中文字形已固化，适合演示文稿和聊天预览。
- [render_architecture.py](../scripts/render_architecture.py)：图形布局与文字的可编辑源文件，使用Python标准库生成SVG和HTML；不参与服务运行。

以下命令在独立服务根目录执行：

```sh
python3 scripts/render_architecture.py
# 可选：渲染PNG；绘图环境需安装CairoSVG并提供Noto Sans SC等中文字体。
python3 scripts/render_architecture.py --png
```

SVG/HTML使用本地字体回退，优先Noto Sans SC；无需下载模型、调用NAS或重新运行记忆评测。更新涉及行为时应先与[整体设计](../DESIGN.md)、[上下文方案](CONTEXT_AND_NOTES.md)及[记忆架构](MEMORY_ARCHITECTURE.md)核对，再生成图形。

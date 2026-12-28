# 在 `192.168.74.194` 更新并验收 `agent-session-service`

这份手册面向没有 Linux 部署经验的同事。它描述的是**已有旧版服务的原位更新**：保留原安装目录、SQLite 数据库、启动方式和模型服务，只替换经过校验的 ARM64 程序。当前现场安装目录是 `/volume2/@aiconsole/agent_session_service`，但脚本会动态发现真实目录，不能把卷号写死到自动化脚本中。

编译机是 `192.168.75.199`，NAS 是 `192.168.74.194`。以下命令默认在编译机的 Bash 终端执行；命令中的 `ssh` 会在 NAS 上执行引号内的部分。

## 1. 更新前要知道的事情

- NAS 上的服务由原有 `start-session.py` 管理，没有另建 systemd unit、容器、端口或第二个长期实例。
- 三个业务入口是 Unix Socket：`/run/agent-session/ha_agent.sock`、`master.sock`、`uclaw.sock`。
- 新版就绪探针是 `GET /healthz?ready=true`；旧版 `/readyz` 已不存在，不能再用它判断新版是否就绪。
- 数据库升级由新版程序启动时执行，当前数据库版本为 SQLite `user_version=17`。不能手工删除数据库或直接修改 `PRAGMA user_version`。
- 更新脚本在停服前会检查进程、配置、模型地址、UID、数据库完整性和未完成任务；失败回退会同时恢复 `session.sqlite3`、`session.sqlite3-wal` 和 `session.sqlite3-shm`（存在时）。

## 2. 准备源码和交叉编译工具

```bash
cd /data/Lynne.Zhou/a36-a37/agent-session-service
pwd
ls Cargo.toml Cargo.lock config/service.example.toml scripts/{package_194.sh,update_194.py,smoke_194.py}

umask 077
export PATH="$HOME/.cargo-agent/bin:$HOME/.cargo/bin:$PATH"
cargo +1.96.0 --version
rustup target list --installed --toolchain 1.96.0
export ARM_GNU_BIN=/opt/cross-toolchain/arm-gnu-toolchain-13.2.Rel1-x86_64-aarch64-none-linux-gnu/bin
"$ARM_GNU_BIN/aarch64-none-linux-gnu-gcc" -dumpmachine
```

需要看到 Rust `1.96.0`、目标 `aarch64-unknown-linux-gnu` 和交叉编译器目标 `aarch64-none-linux-gnu`。项目有本地未提交修改时不要执行 `git reset` 或 `git clean`；打包使用当前磁盘上已保存的代码。

## 3. 在编译机运行回归测试并生成安装包

```bash
CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target \
  cargo +1.96.0 test --locked -j 5 \
  --test api_uds --test context_turns --test resilient_maintenance \
  --test public_agent_roles --test dream_new_policy_rescore --test message_note_flows \
  --test partition_maintenance --test recall_contract --test lifecycle_contract \
  --test langfuse_integration

bash scripts/package_194.sh
file target/aarch64-unknown-linux-gnu/release/ug-agent-sessiond
tar -tzf reports/session-194.tar.gz
PKG_SHA=$(sha256sum reports/session-194.tar.gz | cut -d' ' -f1)
printf 'package sha256=%s\n' "$PKG_SHA"
```

`file` 应显示 ARM64/aarch64。安装包只应包含程序、示例配置和校验文件，不要上传整个仓库、`.env.local`、数据库或 `target/`。本次已生成的包 SHA256 是 `637035d1cfc6c457969db491198b31c1ff52178ed57fef5f3efe34e1467455fc`，程序 SHA256 是 `f8d9646a4e07fa47a0582072b70902261d5033b2d0dded58fea269557ec02ff8`。

## 4. 连接 NAS 并动态找到真实服务目录

使用已经有权限管理原服务目录的 NAS 账号。不要切成 root 安装，也不要根据仓库示例猜目录：

```bash
read -rp 'NAS SSH 用户名：' NAS_USER
NAS="${NAS_USER}@192.168.74.194"
ssh "$NAS" 'uname -m; python3 --version; id -u; sudo -n true && echo sudo-ok'

ROOT=$(ssh "$NAS" 'python3 -' <<'PY'
from pathlib import Path
import os
roots=[]
for root in Path('/').glob('volume*/@aiconsole/agent_session_service'):
    pidfile=root/'run/pid'
    if not pidfile.is_file(): continue
    raw=pidfile.read_text().strip()
    if not raw.isdigit(): continue
    pid=int(raw)
    exe=(Path('/proc')/str(pid)/'exe').resolve()
    if exe.name == 'ug-agent-sessiond' and exe.parent.parent == root/'releases' and root.stat().st_uid == os.getuid():
        roots.append(root)
if len(roots) != 1:
    raise SystemExit('无法唯一定位正在运行的 agent-session-service')
print(roots[0])
PY
)
printf 'service root=%s\n' "$ROOT"
ssh "$NAS" "cd '$ROOT' && df -h . && ls -ld data releases logs run && ls -l start-session.py service.toml"
```

如果没有唯一找到目录、当前进程不是 `ug-agent-sessiond`、账号没有 `sudo -n` 权限，先停止操作并排查。更新前可查看当前服务：

```bash
ssh "$NAS" 'ps -C ug-agent-sessio -o pid,stat,comm,args; sudo -n ss -xlpn | grep /run/agent-session/ || true'
ssh "$NAS" 'sudo -n -u master-agent -- /usr/bin/curl -fsS --max-time 5 --unix-socket /run/agent-session/master.sock http://localhost/healthz?ready=true'
```

## 5. 上传包并执行原位更新

```bash
UPLOAD=$(ssh "$NAS" "cd '$ROOT' && umask 077 && mktemp -d ./upload.XXXXXXXX")
ssh "$NAS" "umask 077; cd '$ROOT/$UPLOAD' && cat > session-194.tar.gz && sha256sum session-194.tar.gz" < reports/session-194.tar.gz

ssh "$NAS" "cd '$ROOT' && python3 - '$UPLOAD/session-194.tar.gz' '$PKG_SHA'" < scripts/update_194.py
```

更新脚本会完成以下动作：锁定安装目录；确认只有一个正确的旧进程；记录旧程序和配置校验和；检查 SQLite；备份旧程序、配置、启动脚本和数据库；停止旧进程；安装新 release；让新版执行数据库迁移；把 `start-session.py` 中旧的 `/readyz` 自动改为 `/healthz?ready=true`；启动同一套三个 Socket；验证 `/healthz` 和 `/healthz?ready=true`；最后确认运行中的程序 SHA256。

成功输出应包含新 release、三个 Socket 健康/就绪通过和 `user_version=17`。本次实际运行程序为：

```text
/volume2/@aiconsole/agent_session_service/releases/20261221-153538-f8d9646a/ug-agent-sessiond
```

新版实际配置的关键项为：

| Agent | UID | Socket | 公共记忆写权限 |
|---|---:|---|---|
| `ha_agent` | 0 | `/run/agent-session/ha_agent.sock` | 否 |
| `master-agent` | 999 | `/run/agent-session/master.sock` | 是 |
| `uclaw` | 995 | `/run/agent-session/uclaw.sock` | 否 |

模型配置仍是 `Qwen3.5-4B-llm`，模型 Socket 是 `/var/run/ugreen.aiconsole.public.sock`，Langfuse 保持关闭；新版业务参数（默认语言、prompt v2、上下文上限、召回候选数和私有记忆超时）由新版 `service.toml` 生效。

## 6. 用新版接口做在线功能验收

更新完成后执行：

```bash
ssh "$NAS" 'python3 -u -' < scripts/smoke_194.py
```

脚本会在 NAS 上生成随机 synthetic owner/home/thread，只写入隔离测试数据，并在结束时删除。不要把脚本改成真实用户身份。最后一行必须是：

```text
FAILED CHECKS: []
```

验收范围包括：

- 三个 Socket 的 `/healthz` 和 `/healthz?ready=true`；
- `PUT/GET /v1/threads`、`DELETE /v1/threads/{thread_id}` 以及线程消息查询；
- `POST /v1/messages` 的 `user → tool → assistant` 完整轮次、重复消息幂等和同 ID 冲突；
- `/v1/context/public` 过滤 tool 细节，`/v1/context/private/recent` 保留完整私有轮次；
- `/v1/private-entries` 写入、重复写入、查询和清理；
- 公共记忆 `PUT/GET/recall/DELETE`，以及只有 `master-agent` 能写公共记忆；
- 私有记忆 `PUT/GET/recall/DELETE`、CAS 冲突和 Agent 隔离；
- 私有记忆模型召回正常路径，以及 `timeout_ms=0` 的 `model_bypassed`、BM25 降级路径；
- 私有上下文搜索正常路径和 FTS5/BM25 降级路径；
- 普通 Agent 访问管理员擦除接口时不能越权。

`/v1/admin/subjects/{owner_id}:purge` 只在独立 Admin Socket 上开放。本机正式配置没有 Admin Socket，所以正常验收只检查普通 Socket 返回 `403`，不在正式数据库里伪造管理员场景。

本次在线验收结果：三个 Socket 健康/就绪通过；消息幂等和冲突、线程和权限、公共/私有记忆 CRUD、跨 Agent 隔离、模型召回和降级、私有上下文搜索均通过，`FAILED CHECKS: []`。模型召回实测约 2.2 秒；这是本次现场耗时，不是 SLA 承诺。

## 7. 清理上传临时包

确认第 6 步通过后，只删除本次上传目录和包，保留回滚备份：

```bash
if [[ ${UPLOAD:-} =~ ^\./upload\.[[:alnum:]_]{8}$ ]]; then
  ssh "$NAS" "cd '$ROOT' && rm -- '$UPLOAD/session-194.tar.gz' && rmdir -- '$UPLOAD'"
else
  echo 'UPLOAD 名称不符合预期，取消清理'
fi
```

不要删除 `backup-session-*.tar.gz`，其中包含升级前的程序、配置和数据库回滚副本；本地 `reports/session-194.tar.gz` 作为交付包保留。NAS 上的临时测试脚本也应删除：

```bash
ssh "$NAS" 'rm -f /tmp/online_smoke_194.py /tmp/online_smoke_194_v2.py /tmp/online_smoke_194_v3.py /tmp/online_smoke_194_final.py /tmp/online_smoke_194_final.log'
```

## 8. 常见问题和回滚

| 现象 | 处理方式 |
|---|---|
| `Wrong package or SHA256` | 重新计算 `PKG_SHA` 并重新上传同一个包。 |
| `Jobs not drained` | 暂停业务写入，等待旧版维护任务结束；不要删表。 |
| `Database check failed` / `unsupported_database_version` | 停止升级，确认源码版本和迁移路径；不要手工改库。 |
| `/healthz?ready=true` 返回 503 | 检查模型 Socket、SQLite 权限和进程日志；不要创建第二个服务。 |
| `Connection reset by peer` | 检查调用账号、`sudo -u`、Socket 文件权限和进程是否只有一个。 |
| 默认召回 `degraded=true` | 查看 `reason`。模型忙时可重试；`timeout_ms=0` 的 `model_bypassed` 是专门的预期降级。 |

回滚前先停止业务写入并保留当前备份。不要直接覆盖 `data/`。应使用升级脚本创建的唯一 `backup-session-*.tar.gz`，由维护人员根据旧程序与新程序的数据库迁移差异执行回退；回退时必须同时恢复 SQLite 主库、WAL、SHM（若存在），再启动原 `start-session.py` 并重新跑三个 `/healthz` 探针。

## 9. 本次部署记录

- NAS 安装目录：`/volume2/@aiconsole/agent_session_service`。
- 数据库：SQLite `user_version=17`，`quick_check=ok`，`application_id=1095978290`。
- 回滚备份：`/volume2/@aiconsole/agent_session_service/backup-session-20261221-153538.tar.gz`。
- 安装包 SHA256：`637035d1cfc6c457969db491198b31c1ff52178ed57fef5f3efe34e1467455fc`。
- 程序 SHA256：`f8d9646a4e07fa47a0582072b70902261d5033b2d0dded58fea269557ec02ff8`。

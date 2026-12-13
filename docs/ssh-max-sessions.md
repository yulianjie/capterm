# SSH 并发通道限制与远端配置

多个 Bot 同时启动，部分任务立即报 `Failed to open channel (ConnectFailed)`，而已有终端和其他任务仍能运行时，先核对**远端 SSH 服务端**的日志。如果对应连接在同一时间出现 `no more sessions`，再检查 `MaxSessions`。单凭客户端报错无法确定原因。

**临时处理方式**

让已运行的任务继续，等一部分结束后，在 CapTerm 的任务详情中点「重试任务」。没有服务器管理权限时，可将同一主机上的任务分批派发。若任务已开始执行后才中断，先核对远端进程和产出，避免重复执行。

## 一条 SSH 连接能跑多少任务

OpenSSH 的 [MaxSessions](https://man.openbsd.org/sshd_config#MaxSessions) 限制**每条 SSH 网络连接**能同时打开的会话通道数，默认值为 10。不同 SSH 连接分别计数。CapTerm 中的多个 Bot 会话可以复用同一条连接，打开新聊天不会单独分配通道额度。

例如，两个已有的 Bot 会话各有一个任务在运行，此时第三个会话同时派发 8 个任务。

| 同一条 SSH 连接上的用途 | 占用通道数 |
| --- | ---: |
| 已打开的远端终端 | 1 |
| 已建立的 SFTP 会话 | 1 |
| 其他 Bot 会话正在执行的远端命令 | 2 |
| 本轮成功启动的远端命令 | 6 |
| **合计** | **10** |

此时剩下 2 个任务可能在启动 CLI 前就被拒绝。主助手调用和主机监控等远端命令也可能短时占用通道。估算上限时，按同一连接上各会话的并发峰值计算，给终端、SFTP 和临时命令留出余量。

调整的是远端 `sshd_config`。本机 `~/.ssh/config` 无法提高服务端额度。[MaxStartups](https://man.openbsd.org/sshd_config#MaxStartups) 控制尚未通过认证的连接数，与这里的限制分开。

## 1. 确认服务端日志和当前上限

以下示例适用于 Ubuntu 24.04 上的 OpenSSH，使用远端 Bash 和 `sudo`。其他系统先核实 SSH 服务名、配置路径和日志位置。**保留当前管理连接，直到另一条新连接验证成功。** 如果目标账号没有管理权限，请管理员代为操作。

在远端查看最近的拒绝记录、服务状态和配置文件入口。按故障发生时间调整查询范围，并留意本机与服务器的时钟差异。

```bash
sudo journalctl -t sshd -t sshd-session --since '30 minutes ago' --no-pager --grep 'no more sessions'
systemctl show ssh.service -p ActiveState -p CanReload
sudo grep -nEi '^[[:space:]]*(Include|Match|MaxSessions)[[:space:]]' /etc/ssh/sshd_config
```

在目标 SSH 登录会话中运行下面的命令，记录全局值和该账号的有效值。管理员代查时，将 `target_user` 换成 Bot 实际使用的远端用户名。若有来源地址或主机名匹配规则，使用 Bot 连接在服务器端对应的地址与主机名。

```bash
target_user=$(id -un)
read -r client_ip client_port server_ip server_port <<< "$SSH_CONNECTION"
conn="user=$target_user,host=$client_ip,addr=$client_ip,laddr=$server_ip,lport=$server_port"
sudo /usr/sbin/sshd -t
sudo /usr/sbin/sshd -T | grep '^maxsessions '
sudo /usr/sbin/sshd -T -C "$conn" | grep '^maxsessions '
```

`sshd -t` 成功时通常没有输出。`sshd -T -C` 会计算适用于这次连接的 `Match` 规则。只查看主配置中的 `#MaxSessions 10` 注释可能漏掉账号覆盖值。命令含义见 [sshd 手册](https://man.openbsd.org/sshd#T)。

## 2. 仅为 Bot 登录账号提高上限

示例将单个账号的上限从 10 调到 **32**，同一账号的其他 SSH 客户端也会使用这个上限。32 是示例值，可按实际并发量和远端资源调整。提高上限会允许更多进程同时运行。

先确认主配置在全局区域包含 `Include /etc/ssh/sshd_config.d/*.conf`，并且 `CanReload=yes`。Ubuntu 默认支持[独立配置片段](https://ubuntu.com/server/docs/how-to/security/openssh-server/)。若该路径已存在，先检查内容并将原件备份到 `*.conf` 匹配范围之外，避免覆盖其他规则。

```bash
sudoedit /etc/ssh/sshd_config.d/90-capterm-maxsessions.conf
```

写入以下两行。将 `botuser` 替换为实际登录用户名，使用单个明确的账号名。

```text
Match User botuser
    MaxSessions 32
```

在同一个管理终端中复查。`conn` 沿用第 1 步的值。

```bash
sudo /usr/sbin/sshd -t &&
  sudo /usr/sbin/sshd -T -C "$conn" | grep '^maxsessions '
sudo /usr/sbin/sshd -T | grep '^maxsessions '
```

**只有语法检查通过、目标账号显示 `maxsessions 32` 且全局值保持原样时，才执行下一步。** 若账号值没有变化，先核对用户名、`Include` 路径以及其他更早匹配的 `Match` 规则。检查失败时修正或撤回本次编辑，保留原有服务运行。

## 3. 平滑重载并验证新连接

在远端重载 SSH 服务，确认输出为 `active`。

```bash
sudo systemctl reload ssh.service && systemctl is-active ssh.service
```

**已有连接沿用建立时的额度。** 在本机另开一个终端，用下面的命令建立一条独立连接。将 `my-server` 换为已配置的 SSH 主机别名，或使用实际的用户名、主机和端口。

```sh
ssh -o ControlPath=none my-server
```

1. 确认新连接可以登录和执行命令。可在新连接中重跑第 1 步的有效配置检查。
2. 等待原连接上的 Bot 任务和文件传输结束，再在 CapTerm 中断开并重新连接该主机。仅新建 Bot 会话可能仍会复用旧连接。
3. 逐步恢复并发任务，检查原先失败的任务能否启动，以及服务端是否还有新的 `no more sessions`。配置查询只反映磁盘上的规则，验证并发时应在同一条新连接上打开多个会话通道。分别登录多次无法验证单条连接的上限。

## 4. 回退

如果新连接验证失败，继续使用保留的管理终端。用 `sudoedit` 打开第 2 步的文件。如果文件是本次新建的，删除或注释本次添加的两行。如果修改了原有文件，恢复之前的备份。重新运行第 1 步的检查，确认账号值和全局值恢复。若已经重载过服务，再按第 3 步重载并验证一条新连接。

如果通道已经打开，随后出现 `Unknown option: -` 或模型不可用等 CLI 错误，按 [Bot CLI 配置指南](bot-cli-setup.md)检查启动程序、参数和模型。

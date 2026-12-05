[English](README.md) | 中文

# Claude Guard Proxy

夹在 Claude Code 和 new-api 网关之间的本地敏感词改写代理。一个二进制，外加 `config` 和敏感词文件。

```
Claude Code ──► 本代理(127.0.0.1:8787) ──► new-api 网关 ──► Claude
                     │                          │
                出站：原词→占位符          网关只看到占位符，永远不触发敏感词
                入站：占位符→原词          你本地的对话完全无感
```

## 为什么这能解决「模型手误发敏感词」

- 词表只存在于本地文件，模型从头到尾看不到原词，不存在「越禁越说」的反向激活。不要把词表写进 CLAUDE.md 或 system prompt。
- 改写发生在请求离开本机之前，覆盖用户输入、system prompt、多轮历史、工具参数和工具结果。
- 占位符（如 `⟦SG1⟧`）对网关无害，响应回到本机后再逐字还原。
- 多轮对话不会泄漏：客户端把还原后的原词作为历史再发出来时，出站会再次掩码。

## 匹配规则

- 中文词：子串匹配，长词优先（「敏感词AB」先于「敏感词A」，不会截断）
- 英文/数字词：默认忽略大小写，并要求 ASCII 词边界
  - `cat` 不会误伤 `category`
  - 「于cat……」这种中英混排能命中
  - `cat_cat` 视为一个词，不会拆开

会改写的请求：`POST` 且路径以 `/v1/messages` 或 `/v1/messages/count_tokens` 结尾。其它路径原样转发。

## 目录里放这三个文件

```
claude-guard              二进制
config                    从 config.example 复制
sensitive_words.txt       一行一个敏感词，# 开头是注释
```

`config` 示例：

```
UPSTREAM=http://127.0.0.1:3000
HOST=127.0.0.1
PORT=8787
WORDS=sensitive_words.txt
```

`UPSTREAM` 是 new-api 网关地址，不要末尾 `/`。`WORDS` 用相对路径时，相对于 `config` 所在目录，不跟当前工作目录走。

## 编译

使用前请先准备好 Rust 环境，并确认 `cargo` 已在 `PATH` 中。一般用 [rustup](https://rustup.rs/) 安装。

在要运行它的机器上：

```bash
cargo build --release
cp target/release/claude-guard .
cp config.example config
# 编辑 config 里的 UPSTREAM，以及 sensitive_words.txt
```

## 启动

```bash
./claude-guard
```

不带参数时，先找二进制旁边的 `config`，再找当前目录的 `config`。也可以指定路径：

```bash
./claude-guard /opt/guard/config
```

然后把 Claude Code 的接口地址改成 `http://127.0.0.1:8787`（CC-Switch，或 `.claude/settings.json` 里的 `ANTHROPIC_BASE_URL`）。密钥仍是原来的 new-api 密钥，代理会原样转发。改 `config` 或词表后，重启进程才生效。

## 常驻运行（systemd）

```bash
sudo mkdir -p /opt/guard
sudo cp claude-guard config sensitive_words.txt /opt/guard/
```

`/etc/systemd/system/claude-guard.service`：

```ini
[Unit]
Description=Claude Guard Proxy
After=network.target

[Service]
ExecStart=/opt/guard/claude-guard
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now claude-guard
systemctl status claude-guard
journalctl -u claude-guard -f
```

## 验证是否生效

1. 日志出现 `POST /v1/messages` 且 Claude Code 不再因网关敏感词中断。
2. 让 Claude 输出一个词表里的词，本地能正常看到原文，说明出站掩码和入站还原都在工作。
3. 日志里 `masked=True` 表示这次请求命中了改写。启动日志里的 `loaded N sensitive words` 应为 N > 0。

## 配置项

| 配置 | 默认 | 说明 |
|---|---|---|
| `UPSTREAM` | 必填 | new-api 网关地址，不带末尾 `/` |
| `WORDS` | `sensitive_words.txt` | 敏感词文件，一行一词 |
| `PORT` | `8787` | 监听端口 |
| `HOST` | `127.0.0.1` | 只监听本机。不要对公网开放 |
| `CASE_SENSITIVE` | `false` | `true` 时英文区分大小写 |
| `WORD_BOUNDARY` | `true` | `false` 时英文词不加词边界 |

## 行为说明

- 日志只记时间、路径和是否命中，不记正文。时间是 UTC。
- 监听非回环地址时会打一条警告。
- 上游走配置里的地址，不读取 `HTTP_PROXY`。
- 流式响应按行还原。上游 10 分钟没有任何数据才断开。
- 请求体和一次性 JSON 响应上限 64MB。
- HTTPS 上游使用内置根证书。网关如果是自签名证书，当前不会跳过校验。
- 网关若扫描图片里的文字，本代理管不到，只处理文本。

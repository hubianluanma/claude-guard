English | [中文](README.zh.md)

# Claude Guard Proxy

A local proxy between Claude Code and a new-api style gateway. One binary, plus a config file and a word list.

```
Claude Code ──► this proxy (127.0.0.1:8787) ──► API gateway ──► Claude
                     │                              │
                outbound: word → placeholder   the gateway only sees placeholders
                inbound: placeholder → word    the local chat looks unchanged
```

## Why this works

- The word list stays in a local file. The model never sees the original words, so listing them in a prompt cannot prime it to repeat them. Do not put the list in `CLAUDE.md` or the system prompt.
- Rewriting happens before the request leaves the machine. It covers user input, the system prompt, prior turns, tool arguments, and tool results.
- Placeholders such as `⟦SG1⟧` are harmless to the gateway. They are restored locally on the way back.
- Later turns stay covered. When the client sends the restored words back as history, the outbound pass masks them again.

## Matching

- Chinese words match as substrings, longest first. `敏感词AB` is applied before `敏感词A`, so the shorter word does not cut the longer one apart.
- English and numeric words are case-insensitive by default and require an ASCII word boundary.
  - `cat` does not match `category`
  - a mixed string such as `于cat……` still matches
  - `cat_cat` is one token and is not split

Rewriting applies to `POST` requests whose path ends in `/v1/messages` or `/v1/messages/count_tokens`. Every other path is forwarded unchanged.

## Three files

```
claude-guard              binary
config                    copied from config.example
sensitive_words.txt       one word per line, # starts a comment
```

Example `config`:

```
UPSTREAM=http://127.0.0.1:3000
HOST=127.0.0.1
PORT=8787
WORDS=sensitive_words.txt
```

`UPSTREAM` is the gateway address, without a trailing `/`. A relative `WORDS` path is resolved from the directory that contains `config`, not from the current working directory.

## Build

Install Rust before building. `cargo` must be on your `PATH`. [rustup](https://rustup.rs/) is the usual way to install it.

On the machine that will run it:

```bash
cargo build --release
cp target/release/claude-guard .
cp config.example config
# edit UPSTREAM in config, and edit sensitive_words.txt
```

## Run

```bash
./claude-guard
```

With no arguments, it looks for `config` next to the binary, then in the current directory. A path can also be given explicitly:

```bash
./claude-guard /opt/guard/config
```

Point Claude Code at `http://127.0.0.1:8787`, either through CC-Switch or through `ANTHROPIC_BASE_URL` in `.claude/settings.json`. Keep the existing gateway credential. The proxy forwards it and does not store it. Restart the process after changing `config` or the word list.

## Run under systemd

```bash
sudo mkdir -p /opt/guard
sudo cp claude-guard config sensitive_words.txt /opt/guard/
```

`/etc/systemd/system/claude-guard.service`:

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

## Check that it works

1. The log shows `POST /v1/messages`, and Claude Code no longer stops because the gateway rejected a sensitive word.
2. Ask Claude to print a word from the list. Seeing the original word locally means both the outbound mask and the inbound restore are working.
3. `masked=True` in the log means this request was rewritten. The startup line `loaded N sensitive words` should show N > 0.

## Config

| Key | Default | Meaning |
|---|---|---|
| `UPSTREAM` | required | gateway address, without a trailing `/` |
| `WORDS` | `sensitive_words.txt` | word list, one word per line |
| `PORT` | `8787` | listen port |
| `HOST` | `127.0.0.1` | loopback only. Do not expose this on the public internet |
| `CASE_SENSITIVE` | `false` | when `true`, English matching is case-sensitive |
| `WORD_BOUNDARY` | `true` | when `false`, English words do not require a word boundary |

## Behavior

- Logs record time, path, and whether a request was masked. They do not record the body. Timestamps are UTC.
- Binding to a non-loopback address prints a warning.
- The upstream address comes from `config`. `HTTP_PROXY` is ignored.
- Streaming responses are restored line by line. A stream is closed after 10 minutes with no data from the upstream.
- Request bodies and buffered JSON responses are limited to 64MB.
- HTTPS upstreams use the built-in root certificates. Self-signed certificates are not accepted.
- Text inside images is out of scope. Only text is rewritten.

> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# Zed Personal

基于 [Zed v1.33.0](https://github.com/zed-industries/zed/tree/v1.33.0) 的 Linux 个人版，支持管理 AI 对话、阅读网页和 PDF。个人版版本号和上游版本号分开维护。详见[更新日志](CHANGELOG.md)。

## AI 对话管理中心

通过 `script/zed-personal` 打开项目，按 `Ctrl+Alt+M`，也可以在命令面板搜索 `agent: open conversation center`。扫描或接续 Codex 前，请在个人版的 **Agent Settings → External Agents** 中配置 Codex，并打开本地项目文件夹。

| 想做的事 | 操作 |
| --- | --- |
| 按原话找对话 | 打开 **全文搜索**，输入正文片段，点 **查看** 跳到第一处匹配。 |
| 整理常用对话 | 在 **全文搜索** 里点星标收藏，点 **分类** 填写分类名。可组合使用关键词、**仅收藏** 和分类筛选。 |
| 备份或恢复 Codex 对话 | 打开 **自动备份**，按标题、项目路径或会话 ID 查找。点 **查看** 阅读原文，点 **接续到 Codex** 在原项目中生成新草稿。 |
| 跨对话保留项目进度 | 打开 **项目记忆**，填写背景、决定和待办，点 **保存备注**。可用 **查看 Markdown** 核对备注和最近会话摘录。 |
| 从 Zed 稳定版迁移 | 点 **读取稳定版**，按标题、项目路径或会话 ID 筛选。点单行的 **导入** 或 **导入当前结果**。 |
| 找到其他 Codex 会话 | 点 **扫描 Codex**，导入当前连接能列出的会话。已经导入的 ID 会自动跳过。 |
| 接着用原会话 | 在 **我的对话** 中点 **打开**。导入时只保存索引，打开时才由原代理加载消息。 |
| 带入 ChatGPT 或 Markdown 资料 | 点 **本地文件 → 导入文件…**，选择解压后的 `conversations.json` 或 Markdown。也可先粘贴文件绝对路径。点 **查看** 阅读，或点 **接续到 Codex** 生成待审核的新草稿。 |

如果提示 **会话正被占用**，在另一个客户端关闭该会话后点 **重试**。如果提示 **未找到原会话**，请核对账号和项目路径。两种情况下都可以点 **查找备份**，自动填入原会话 ID。仅有 ID 无法还原丢失的消息。

### 全文搜索、收藏和分类

在未共享的本地项目中，按 `Ctrl+Alt+M` → **全文搜索**。留空可以浏览本机所有项目的 Codex 自动备份，以及已导入的 Markdown 和 ChatGPT 对话。只有会话索引的记录仍可在 **我的对话** 中查找。要搜索其正文，请在自动备份开启时成功打开原 Codex 会话一次，或导入已有的文本副本。

- 输入连续的原文片段，最多 512 个字符，忽略大小写。搜索也会检查标题、来源、项目路径或会话 ID。正文匹配会显示高亮摘录，点 **查看** 在 Markdown 编辑器中选中首次匹配的文字。点 **接续到 Codex** 仍按整条对话生成待审核草稿，超长时保留首尾。
- 点星标可收藏或取消收藏。每个副本可以有一个分类，最多 24 个字符，清空后保存即可移除分类。**重置筛选** 保留当前关键词，**刷新** 会重新读取本地副本和标记。
- 搜索在后台逐份读取本地记录，不联网，也不建立额外的正文索引。资料较多时请等待扫描完成。收藏状态和分类名以明文保存在个人版数据目录的 `conversation-backups/marks.json`，移除副本会清理对应标记。

### 自动备份与项目记忆

自动备份默认开启。在个人版中打开已有 Codex 会话或发送新消息后，应用会在本地保存该会话中可见的用户和助手文本。只导入索引不会备份原文。范围限于本机未共享项目的 Codex 主会话，跳过工具、思考内容、附件和未发送草稿。

按 `Ctrl+Alt+M` → **自动备份** → **暂停自动备份** 可以暂停所有本地项目的备份，重启后仍然有效。暂停不会清理旧副本。要删除一份备份，请使用对应行的移除按钮并确认。开启备份后再次加载原会话，会重新保存可见历史。

项目记忆按打开的项目根目录组合隔离。它在本地摘录最近 5 份备份的最初请求、最近请求、回复和待核对的任务，不调用模型。请将已经确认的决定写入备注。改动后需要点 **保存备注**，清空并保存即可删除备注。移动项目目录或更改多根工作区的文件夹组合会对应另一份项目记忆。

备份和备注以**明文**保存在 `$XDG_DATA_HOME/zed-personal/conversation-backups/`，默认位于 `~/.local/share/zed-personal/conversation-backups/`。其中可能包含代码、项目路径和敏感文字。备份只在本机保存，不会写入项目仓库。接续会创建需要审核的新草稿，保留原会话。

本地文件副本以明文保存在个人版数据目录的 `conversation-library/` 下，移除副本不会删除源文件。ChatGPT 导入只保留当前分支的可见对话文本。接续超过 32,000 字符的记录时，草稿保留开头 8,000 和结尾 24,000 个字符，全文仍可在本地查看。请在发送前核对内容。

## 在编辑器里浏览

按 `Ctrl+Alt+U`，或选择 **File → New Browser Tab**。地址栏接受 HTTP(S) 网址、搜索词和本地 PDF 的绝对路径。只在按回车提交搜索词时将查询发给 DuckDuckGo。要并排阅读，先在编辑器里按 `Ctrl+\` 向右分屏，再打开浏览器。

| 快捷键 | 网页获得焦点时的操作 |
| --- | --- |
| `Ctrl+L`、`Ctrl+F` | 编辑地址、页内查找 |
| `Alt+←`、`Alt+→` | 后退、前进 |
| `Ctrl+R`、`Ctrl+Shift+R` | 刷新、忽略缓存刷新 |
| `Ctrl++`、`Ctrl+-`、`Ctrl+0` | 放大、缩小、恢复原始大小 |
| `Ctrl+T`、`Ctrl+W` | 新建、关闭浏览器标签 |
| `Ctrl+Tab`、`Ctrl+Shift+Tab` | 切换同一窗格内的标签 |
| `Ctrl+Shift+P`、`F6` | 打开命令面板、把键盘焦点交还给 Zed |

每个浏览器标签使用独立的临时 WebKit 会话，登录状态不在标签之间共享，关闭后不保留。当前禁用文件上传、下载和网站权限请求。网页不能直接打开本机文件。阅读本地 PDF 时，请在地址栏输入绝对路径。

## 编译和运行

按 [Linux 构建指南](docs/src/development/linux.md) 准备 Zed 的开发依赖。浏览器还需要 X11、系统 Python 3、PyGObject、GTK 3 和 WebKitGTK 4.1。Ubuntu 24.04 可使用以下命令。

```sh
sudo apt install python3-gi gir1.2-gtk-3.0 gir1.2-webkit2-4.1
cargo build --locked -p zed --bin zed
./script/zed-personal .
```

启动脚本使用 `$XDG_DATA_HOME/zed-personal`（默认 `~/.local/share/zed-personal`），配置在该目录的 `config/settings.json`。可以和稳定版并存。脚本使用 X11，在 Wayland 桌面上需要 XWayland。开发版从本地构建目录运行，更新后需重新编译。

[Rust 端](crates/zed/src/zed/browser.rs) 将浏览器注册为工作区标签，控制显示区域和焦点。[WebKitGTK 端](crates/zed/src/zed/browser_webkit.py) 运行在单独进程中，通过标准输入输出与 Zed 通信。Python 源码编译时嵌入二进制，修改后也需要重新构建。地址栏规则可以脱离图形环境单独测试。

```sh
python3 -B -m unittest discover -s crates/zed/src/zed -p test_browser_webkit.py -v
```

---

# Zed

[![Zed](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/zed-industries/zed/main/assets/badge/v0.json)](https://zed.dev)
[![CI](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml/badge.svg)](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml)

Welcome to Zed, a high-performance, multiplayer code editor from the creators of [Atom](https://github.com/atom/atom) and [Tree-sitter](https://github.com/tree-sitter/tree-sitter).

---

### Installation

On macOS, Linux, and Windows you can [download Zed directly](https://zed.dev/download) or install Zed via your local package manager ([macOS](https://zed.dev/docs/installation#macos)/[Linux](https://zed.dev/docs/linux#installing-via-a-package-manager)/[Windows](https://zed.dev/docs/windows#package-managers)).

Other platforms are not yet available:

- Web ([tracking discussion](https://github.com/zed-industries/zed/discussions/26195))

### Developing Zed

- [Building Zed for macOS](./docs/src/development/macos.md)
- [Building Zed for Linux](./docs/src/development/linux.md)
- [Building Zed for Windows](./docs/src/development/windows.md)

### Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for ways you can contribute to Zed.

Also... we're hiring! Check out our [jobs](https://zed.dev/jobs) page for open roles.

### Licensing

Zed source code is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked.

License information for third party dependencies must be correctly provided for CI to pass.

We use [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) to automatically comply with open source licenses. If CI is failing, check the following:

- Is it showing a `no license specified` error for a crate you've created? If so, add `publish = false` under `[package]` in your crate's Cargo.toml.
- Is the error `failed to satisfy license requirements` for a dependency? If so, first determine what license the project has and whether this system is sufficient to comply with this license's requirements. If you're unsure, ask a lawyer. Once you've verified that this system is acceptable add the license's SPDX identifier to the `accepted` array in `script/licenses/zed-licenses.toml`.
- Is `cargo-about` unable to find the license for a dependency? If so, add a clarification field at the end of `script/licenses/zed-licenses.toml`, as specified in the [cargo-about book](https://embarkstudios.github.io/cargo-about/cli/generate/config.html#crate-configuration).

## Sponsorship

Zed is developed by **Zed Industries, Inc.**, a for-profit company.

If you’d like to financially support the project, you can do so via GitHub Sponsors.
Sponsorships go directly to Zed Industries and are used as general company revenue.
There are no perks or entitlements associated with sponsorship.

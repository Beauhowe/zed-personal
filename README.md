> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# Zed Personal

基于 [Zed v1.33.0](https://github.com/zed-industries/zed/tree/v1.33.0) 的个人开发分支。在 Linux 的 Zed 窗口里打开网页和 PDF，可以一边读论文一边编辑笔记。原项目的介绍和许可证信息保留在下方。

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

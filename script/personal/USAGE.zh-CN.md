# Zed Personal @VERSION@ · Ubuntu 24.04 x86_64

这是基于 Zed 1.33.0 修改的 Linux 桌面版。需要可用的 Vulkan 驱动和 X11 显示服务。使用 Wayland 桌面时请启用 XWayland。

## 安装与启动

下载适合本机的文件和同名 `.sha256`。核对发布来源后，在下载目录执行以下命令。

```bash
sha256sum -c zed-personal_@VERSION@_amd64.deb.sha256
sudo apt install ./zed-personal_@VERSION@_amd64.deb
zed-personal --version
zed-personal .
```

也可以从应用菜单启动 **Zed Personal**。安装包使用 `/opt/zed-personal` 和 `/usr/bin/zed-personal`，保留已有的 `zed` 命令，不注册 `zed://` 链接。需要卸载时使用 `sudo apt remove zed-personal`，个人资料仍保留在本机。更新请退出所有个人版窗口，再安装新包。

## 免安装使用

压缩包适用于同一系统，需要本机已提供运行库。可在解压后查看 `share/doc/zed-personal/dependencies.txt`。在全新的目标目录解压，保留整棵目录树。

```bash
sha256sum -c zed-personal-@VERSION@-linux-x86_64.tar.zst.sha256
tar --zstd -xf zed-personal-@VERSION@-linux-x86_64.tar.zst
./zed-personal/bin/zed-personal .
```

## 第一次打开项目

建议用启动器打开自己的项目目录。只信任已确认来源的工程。启动器接受本地文件和目录，支持带空格的路径。参数看起来像选项时可在路径前添加 `--`。

| 快捷键 | 用途 |
| --- | --- |
| Ctrl+Alt+N | 打开个人版设置，选择菜单语言、字体和主题 |
| Ctrl+Alt+O | 切换编程、科研、训练、写作或浏览模式 |
| Ctrl+Alt+M | 打开对话中心，导入本地对话或查看备份 |
| Ctrl+Alt+U | 新建浏览器标签，输入网址或 PDF 绝对路径 |
| Ctrl+Alt+K | 在编辑器打开论文库，也可以使用 File → Paper Library |
| Ctrl+Alt+Q | 展开本地训练监控 |
| Ctrl+Alt+X | 查看实验、比较曲线和选择权重 |
| Ctrl+Alt+V | 打开 SSH 远程训练窗口 |

远程监控需要已核验指纹、支持密钥登录的 Linux 主机，并且远端有 `/usr/bin/python3`。交互终端首次连接时请先核对主机指纹。训练命令需要手动检查和执行。GPU 读数依赖相应机器上的 NVIDIA 驱动和 `nvidia-smi`。

### 可选 LaTeX 写作

按 `Ctrl+Alt+Shift+D` 打开写作工作台。保存项目内的 `.tex` 文稿后，按 `Ctrl+Alt+Shift+T` 编译，成功后在右侧预览 PDF。中文写作可按需安装 XeLaTeX 和中文支持。

```bash
sudo apt install texlive-xetex texlive-lang-chinese
```

### 可选离线翻译

安装包内含安装脚本。先安装 [uv](https://docs.astral.sh/uv/)，再以普通用户运行 `/opt/zed-personal/script/setup-paper-translator`。压缩包用户在解压目录运行 `./script/setup-paper-translator`。安装时需联网获取依赖和 Argos 打包的 [OPUS-MT 英译中模型](https://github.com/argosopentech/argospm-index)，译文在本机生成。模型作者为 Jörg Tiedemann 和 Santhosh Thottingal，采用 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)。模型保留原说明文件。

## 资料与隐私

请始终使用 `zed-personal` 启动。它将配置、会话和个人版数据保存在 `${XDG_DATA_HOME:-$HOME/.local/share}/zed-personal`，与官方稳定版分开。源码启动器、安装包和压缩包使用同一目录，切换前请退出旧进程，重要资料请先备份。对话副本、论文索引、SSH 收藏、实验记录、网页数据等可能包含明文私人信息。

Codex 需单独配置。对话自动备份默认开启，可在对话中心的 **自动备份** 页暂停。本机 SSH 配置、系统密钥环与外部代理账号仍由各自的服务管理。网页恢复、代理、扩展下载和更新等功能可能访问网络。请在发送草稿前核对内容。

[当前版本源码和完整说明](https://github.com/Beauhowe/zed-personal/tree/v@VERSION@) · [上游 Zed](https://github.com/zed-industries/zed/tree/v1.33.0)

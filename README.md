> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# Zed Personal 1.0

基于 [Zed v1.33.0](https://github.com/zed-industries/zed/tree/v1.33.0) 的 Linux 个人版，支持 AI 对话管理、网页浏览、跨论文检索、LaTeX 写作、本地与 SSH 远程训练监控、强化学习实验对比。个人版版本号和上游版本号分开维护。详见[更新日志](CHANGELOG.md)。

## 安装与升级

从 [v1.0.0 发布页](https://github.com/Beauhowe/zed-personal/releases/tag/v1.0.0) 下载 Ubuntu 24.04 x86_64 的 `.deb` 和同名 `.sha256` 文件。在下载目录先校验，再安装。

```bash
sha256sum -c zed-personal_1.0.0_amd64.deb.sha256 &&
  sudo apt install ./zed-personal_1.0.0_amd64.deb
zed-personal --version
zed-personal .
```

不需要系统安装时，可下载 `.tar.zst` 和对应的校验文件。需要本机已有运行库、Vulkan 驱动和 X11 或 XWayland。在空目录中解压。

```bash
sha256sum -c zed-personal-1.0.0-linux-x86_64.tar.zst.sha256 &&
  tar --zstd -xf zed-personal-1.0.0-linux-x86_64.tar.zst
./zed-personal/bin/zed-personal .
```

个人版使用独立的 `zed-personal` 命令。源码版、安装包和免安装版共用 `${XDG_DATA_HOME:-$HOME/.local/share}/zed-personal`。升级或切换前请退出旧版并备份这个目录。若之前设置过同名的本地启动器，`type -a zed-personal` 可查看命令顺序，`/usr/bin/zed-personal` 可直接启动安装包版本。卸载安装包用 `sudo apt remove zed-personal`，个人数据会保留。

## 个人版设置

在编辑器中按 `Ctrl+Alt+N`，或从 **Zed → 个人版设置** 进入。主菜单和设置中心默认使用简体中文，可切换为英文。其他上游界面、扩展和命令面板沿用原文。设置中心还能切换常驻菜单栏、分别调整界面和编辑器字号、选择主题，以及打开常用工作台。在项目文件树内，原有的新建目录快捷键优先。

## LaTeX 写作工作台

在已信任、未共享的本地项目文件夹内打开一份 `.tex`，按 `Ctrl+Alt+Shift+D` 打开工作台。命令面板也可搜索 `workbench: open writing`。中文论文建议先安装 XeLaTeX 和中文支持。

```bash
sudo apt install texlive-xetex texlive-lang-chinese bubblewrap util-linux
```

- **编译与预览**　保存源文件，按 `Ctrl+Alt+Shift+T` 或点 **编译并预览**。自动模式识别文件开头的 `% !TeX root = ../main.tex` 和主文档的 `% !TeX program = xelatex`。可点引擎按钮轮换 XeLaTeX、LuaLaTeX、pdfLaTeX 和 Tectonic。Tectonic 需要已缓存的离线资源，biblatex 项目可能还需要 Biber。
- **连续写作**　勾选 **保存时编译** 后，在当前文稿保存时重新编译。连续保存会合并等待中的请求，关闭工作区或改用另一份源文件后需重新开启。失败时点文件名和行号跳转，或复制编译日志。成功的 PDF 存在个人版目录的 `latex-previews/` 下，工作台可复制路径。不会覆盖项目内的 PDF，失败时保留上次成功的预览。
- **插入引用**　把单个光标放在正文中，在工作台按键名或标题筛选项目内的 `.bib`，点 **插入引用** 写入 `\cite{键名}`。每次打开重新读取，最多收录 1,000 条，显示前 50 条匹配结果。
- **AI 润色**　选中不超过 12,000 个字符的正文，打开工作台，点 **AI 润色草稿**。需已配置 Codex。选文和保留公式、引用的要求会放进新草稿，由你审核发送。

编译在本地受限环境中读取磁盘上的项目文件，禁止联网和 shell escape，整体限时 45 秒，单文件限 64 MiB。依赖自定义构建脚本、工作区外文件或在线资源的模板可能无法编译。预览和日志可能含有论文内容，请妥善保管。

## 工作模式与工作区记忆

通过 `zed-personal` 打开已信任、未共享的本地项目文件夹。点状态栏的 **工作模式**，或按 `Ctrl+Alt+O`，再按数字键或点选模式。命令面板也可搜索 `workbench`，直接执行对应命令。

| 数字键 | 模式 | 第一次切换时的布局 |
| --- | --- | --- |
| 1 | 编程 | 项目文件树、编辑器、AI 面板和底部终端 |
| 2 | 科研 | 优先切到项目内已打开的 PDF，否则打开论文库，旁边保留 AI 面板 |
| 3 | 训练 | 中间复用或新建终端，底部显示训练监控。按 `Ctrl+Alt+X` 看实验曲线 |
| 4 | 写作 | 优先选择已打开的 `.tex`，其次查找项目根目录的 `main.tex`。有同名 PDF 时并排预览，保留 AI 面板 |
| 5 | 浏览 | 复用网页或打开新标签，保留 AI 面板。按 `Ctrl+Shift+O` 查看书签 |

调好面板和分屏后，点 **保存当前布局** 可立即记住。切换时也会自动保存。**恢复默认布局** 重置当前模式的面板，**回到原布局** 返回使用模式前的视图。写作模式不执行编译命令，生成 PDF 后可再次选择写作。

各模式共用已打开的文件、网页和终端。面板开关、大小、活动标签、匹配的分屏比例及同项目对话标识按项目根目录组合保存在本机数据库中。切换模式不会停止终端任务。重启后文件和终端沿用 Zed 的恢复机制，终端不重放命令，关闭程序前请另行安排长任务。工作模式里点 **接续对话** 可打开保留的同项目会话，遇到会话占用或失效时请到[对话管理中心](#ai-对话管理中心)查看备份。

个人版会随工作区保存浏览器标签、论文库、PDF 预览和阅读工作台的页码。重新打开网页时会发起访问，地址会去掉查询参数和片段，识别为敏感的链接恢复为空白页。需要完整查询参数的页面请手动重新打开。地址路径和本地文件名仍可能包含私人信息。关闭标签后再退出，可以避免下次重新打开它。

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

## 训练监控

用 `script/zed-personal` 打开已信任、未共享的本地项目文件夹。让 AI 执行 `python3 -u train.py` 等训练命令，底部的 **训练监控** 会自动展开，输入焦点留在原处。也可以按 `Ctrl+Alt+Q` 手动开关。关闭面板不会中止训练。

面板显示本机 CPU 和内存用量。如果系统提供 `/usr/bin/nvidia-smi`，还会显示各张 NVIDIA 显卡的负载、显存、温度和功耗。只有进程号与 GPU 计算进程匹配时才显示该进程的显存占用。硬件只在面板打开时定期采样，驱动不可用时仍可看日志。

### 让 AI 启动训练并保留日志

可以直接告诉 AI「在当前项目里用无缓冲模式启动训练，把标准输出和错误输出同时写到项目内一个新的 `.log` 文件」。有些代理直到命令结束才返回文字。想在训练期间看到日志，可以让 AI 采用下面的 Bash 写法，把 `train.py` 换成实际入口。

```bash
set -o pipefail
mkdir -p logs && logfile=$(mktemp logs/train-XXXXXXXX.log) &&
  python3 -u train.py 2>&1 | tee "$logfile"
```

- **AI 工具** 显示当前会话中执行工具返回的文本或终端输出。识别训练入口时会检查结构化命令，忽略旧会话回放、等待确认的命令和普通对话文本。能否实时显示取决于代理何时回传。
- **本地进程** 每隔约 1–2 秒检查当前用户在项目目录树中运行的训练任务，包括从外部终端或 AI 启动的任务。支持常见的 `train.py`、`train_*.py`、`finetune.py`、`python -m 包名.train` 和部分 `torchrun`、`accelerate launch`、`deepspeed` 命令。自定义入口、复杂脚本和很快退出的进程可能无法识别。
- 本地日志来自进程正在写入的项目内普通文件，支持 `.log` 及标准输出、标准错误或 `tee` 指向的 `.txt`、`.out`、`.err`、`.jsonl`。不会读取其他终端或管道中的数据，也不会重写训练命令。仅输出到外部终端且未写文件时，面板可能只有运行状态。
- 使用左右箭头切换日志来源。AI 和本地进程可能各占一项，按 PID 和文件名区分同名训练。**暂停跟随** 可读前文，**跟随最新** 返回最新活动任务。点击 **自动展开** 可改为当前窗口手动展开。**复制日志** 或 `Ctrl+Alt+Shift+Q` 复制面板当前片段。

面板只在内存中保留最多 8 个来源，每个来源最多 800 行、64 KiB，退出后仍可查看最后片段。切换项目范围或关闭窗口后清空。训练脚本和 `tee` 写出的文件会保留在项目内，可能含敏感内容，提交代码前请检查。工具执行完毕或进程退出不代表训练成功，请结合末尾输出和检查点判断。

## 强化学习实验中心

通过 `script/zed-personal` 打开已信任、未共享的本地训练项目。按 `Ctrl+Alt+X` 打开实验中心，或在训练监控里点 **实验中心**。按 `Esc` 返回。可以直接打开已有的实验目录，也可以打开包含 `logs` 文件夹的项目根目录。

| 想做的事 | 操作 |
| --- | --- |
| 跟踪训练 | 让 AI 或终端按[训练监控](#训练监控)的方式启动。监控采集到的训练会自动记录，即使实验中心没有打开。 |
| 看实时曲线 | 点选 **训练曲线** 下的指标，移动鼠标查看附近采样点。每条线按实际 Step 绘制，超出该实验的步数范围时不推算数值。 |
| 比较两次训练 | 点左侧记录选为 A，再点另一行的 **对比** 设为 B。切换到 **参数对比** 查看差异，点 **取消 B** 恢复单项查看。 |
| 管理权重 | 打开 **A 权重**。**最新** 按文件修改时间判断，**设为最佳** 由你指定，可再次点击取消。可复制完整路径。要看 B 的权重，先点选 B 作为 A。 |
| 找 AI 分析 | **复制摘要** 提取指标、步数和参数。**AI 分析** 将摘要放入新的 Codex 草稿。**续训草稿** 会填入选中的权重路径，请 AI 核对训练入口并给出恢复命令。两者都需要先配置 Codex，发送前请核对内容。 |

### 数据来源与限制

- 支持类似 `step=120 reward=5.4 loss=0.12` 的文本、带步数的 JSON 行和常见 RSL-RL 多行日志。普通文本只采集监控看到的片段，未运行个人版时的文本日志不会整份回填。AI 工具和本地进程没有可靠关联时会分别记录。
- 打开实验中心后自动查找项目根目录及 `logs/`、`runs/`、`outputs/`、`checkpoints/`、`weights/` 下的实验。可直接读 `events.out.tfevents.*` 里的常见标量，不需要启动 TensorBoard 服务。支持奖励、损失、回合长度、学习率、价值损失、代理损失，以及 SuperMimic 的想象奖励、世界模型损失、评论家损失和想象回报。只显示有数据的指标。大文件分批读取，写入未完成的记录留待下一次刷新。
- 按实验目录合并事件文件，同一指标和步数更新已有点。建议不同训练使用不同目录。每条曲线最多保留 1,200 个采样点，长训练自动降采样。摘要中的范围来自保留点。参数只提取同目录 `experiment.json`、`params/agent.yaml`、`params/env.yaml` 里可识别的简单字段。
- 支持 `.pt`、`.pth`、`.ckpt`、`.safetensors` 和 `.onnx`。只查看文件元数据，不反序列化模型，不执行恢复命令。文件被替换后，原最佳标记不会套用到新文件。能否恢复优化器和训练步数取决于训练代码与保存内容。
- 每次扫描最多检查 16,384 个目录项，常规目录最多向下 6 层，最多读取 128 个实验目录、256 个事件文件，每个目录最多列出 512 个权重。若发现不全，可以直接打开更具体的项目文件夹。

训练监控记录的名称、时间、来源、状态、目录、文本提取的数值和最佳权重标记以明文保存在个人版数据目录的 `training-experiments/`，按工作区根目录组合隔离。重新打开项目可读取最近的历史，列表最多显示 256 条。事件文件曲线、配置和权重列表从项目重新读取，请保留原文件。实验中心不保存完整命令、原始日志或模型副本。

## SSH 远程训练

按 `Ctrl+Alt+V`，或选择 **File → SSH 远程训练** 打开独立窗口。再次按快捷键会唤起已有窗口。打开窗口不会连接服务器。

1. 在 **主机** 选择 `~/.ssh/config` 中的别名，或输入 `user@host`。端口单独填写，留空使用 OpenSSH 配置。可以收藏多台服务器。同一主机有多个环境时可给它们配置不同的 SSH 别名。
2. 首次连接请先点 **打开交互终端**，核对主机指纹并完成密钥登录。也可以复制 SSH 命令到已有终端。监控和取回日志使用已知指纹与非交互认证，远端 Linux 需要 `/usr/bin/python3` 和 `/proc`。NVIDIA GPU 指标依赖远端 `nvidia-smi`。
3. 只看 CPU、内存和 GPU 可以留空 **项目**。要查看当前账号的训练进程，请填写项目的实际绝对路径。要跟踪日志，再填写相对该目录的路径，例如 `logs/run.log`。点击 **开始监控** 并确认后约每 2 秒刷新一次。
4. **暂停跟随** 暂停日志显示更新，后台仍采样。**断开监控** 或关掉窗口只会停止监控。**训练与续训** 根据 Python 入口、参数和可选权重生成命令，需检查后复制到终端自行运行。填写日志路径时，命令用 `tee -a` 追加输出，请确保目录已存在。交互终端的生命周期由终端及远端环境决定。

监控显示日志末尾 32 KiB，**取回日志** 将不超过 4 MiB 的完整快照另存为新文件。支持本人所有的普通 `.log`、`.out`、`.txt`、`.err`、`.jsonl` 文件，不跟随软链接或读取多硬链接文件。监控最多展示 16 张 GPU 和 16 个匹配的训练进程。该窗口只取回指定日志，不同步工程或权重。

手动收藏会把主机、端口、项目和日志路径以明文写入个人版数据目录的 `ssh-training/connections.json`。请勿填写密码。远程连接由系统 OpenSSH 处理，别名列表只提取主配置文件中的显式名称，其他已配置别名可以手动输入。

## 在编辑器里浏览

按 `Ctrl+Alt+U`，或选择 **File → New Browser Tab**。地址栏接受 HTTP(S) 网址、搜索词和本地 PDF 的绝对路径。只在按回车提交搜索词时将查询发给 DuckDuckGo。要并排阅读，先在编辑器里按 `Ctrl+\` 向右分屏，再打开浏览器。

| 快捷键 | 网页获得焦点时的操作 |
| --- | --- |
| `Ctrl+L`、`Ctrl+F` | 编辑地址、页内查找 |
| `Alt+←`、`Alt+→` | 后退、前进 |
| `Ctrl+D`、`Ctrl+Shift+O` | 切换当前网页的收藏状态、打开书签 |
| `Ctrl+H` | 打开浏览历史，管理网站数据 |
| `Ctrl+S` | 请求下载当前 HTTP(S) 地址的原始文件 |
| `Ctrl+Shift+A` | 将网页选文放入 Codex 草稿 |
| `Ctrl+Alt+P` | 在本地 PDF 预览和论文工作台间切换 |
| `Ctrl+R`、`Ctrl+Shift+R` | 刷新、忽略缓存刷新 |
| `Ctrl++`、`Ctrl+-`、`Ctrl+0` | 放大、缩小、恢复原始大小 |
| `Ctrl+T`、`Ctrl+W` | 新建、关闭浏览器标签 |
| `Ctrl+Tab`、`Ctrl+Shift+Tab` | 切换同一窗格内的标签 |
| `Ctrl+Shift+P`、`F6` | 打开命令面板、把键盘焦点交还给 Zed |

### 登录、书签与历史

通过 `script/zed-personal` 启动后，浏览器标签共享同一份网站数据。默认位置为 `~/.local/share/zed-personal/browser/`，遵循 `XDG_DATA_HOME`。Cookie、缓存、网站存储、书签和历史可能包含敏感数据，保存在本机私有目录，未额外加密。其他名称的数据目录使用临时浏览模式。不要在多个进程中同时打开同一份浏览器资料。

- **保留登录** 取决于网站。WebKit 会保存[网站指定了过期时间的 Cookie](https://webkitgtk.org/reference/webkit2gtk/stable/method.CookieManager.set_persistent_storage.html)，会话 Cookie 随应用退出失效。按 `Ctrl+H` → **清除网站数据** 并再次确认，可清除所有网站的 Cookie、缓存和存储。仍打开的页面可能重新写入数据。
- **书签和历史** 都可按标题或网址搜索。按回车打开首条结果，点右侧垃圾桶删除一条，按 `Esc` 返回网页。书签保留手动收藏的完整网址。历史只记录最近 2,000 个不同的 HTTP(S) 地址，忽略片段、本地 PDF 和含部分常见登录凭据参数的地址。其他查询参数仍可能保留。**清空历史** 不影响登录或书签。

### 下载文件

点击网站的下载链接，或按 `Ctrl+S` 重新请求当前网址。工具栏显示来源和建议文件名，鼠标悬停可查看保存路径。确认 **保存** 后写入系统下载目录，未配置时使用 `~/Downloads`。重名时自动添加 ` (1)` 等后缀。每个标签同时支持一项下载，取消或关掉标签会中止未完成的下载。下载目录需支持硬链接，异常退出可能留下 `.zed-*` 临时目录。

`Ctrl+S` 保存服务器返回的原始文件，例如在线 PDF 或 HTML。动态网页的脚本、图片等资源不会一同打包。仅支持 HTTP(S) 下载。文件上传、网站权限请求和网页直接访问本地文件仍然禁用。

### 选中文字问 Codex

在未共享的本地项目中配置 Codex 后，用鼠标选中网页正文，点工具栏的 **AI** 或按 `Ctrl+Shift+A`。个人版会新建待审核草稿，默认请求用中文解释选文、梳理要点和术语。草稿引用所选文字和来源网址，去掉网址的查询参数和片段，需手动确认发送。选文最多 12,000 个字符，表单和嵌入框不支持此操作。本地 PDF 请先切换到论文工作台。

## 论文知识库

通过 `zed-personal` 启动，在编辑器或内嵌浏览器按 `Ctrl+Alt+K`，也可以选择 **File → Paper Library**。AI 对话输入框有同名快捷键，在那里请使用菜单。首次使用时，点 **选文件** 多选本地 PDF，或点 **选目录** 递归导入。也可以按 `Ctrl+L` 粘贴一个文件或目录的绝对路径并回车。从已打开的本地 PDF 进入论文库会预填路径，确认导入后才会建立索引。

| 想做的事 | 操作 |
| --- | --- |
| 找一段原文 | 按 `Ctrl+F`，输入连续关键词，回车打开命中页。支持中英文，忽略大小写和多余空白。每篇显示一条结果，优先显示首个正文命中页，也搜索批注、高亮、笔记、文件名、标题、作者、年份、DOI、分类与标签。 |
| 整理待读论文 | 选中一篇，设置 **未读 / 在读 / 已读**、收藏、分类和逗号分隔的标签，按 `Ctrl+S` 保存。可组合筛选。打开未读论文后自动改为在读，列表优先显示最近阅读的论文。 |
| 校对信息 | 展开 **编辑标题、作者、年份和 DOI**。没有标题时使用文件名，年份初值取自 PDF 创建日期，DOI 从元数据或首页提取。请核实正式发表信息。 |
| 回顾笔记 | 选择 **有笔记或标记** 筛选论文。在右侧查看单篇的整篇笔记和标记列表，点击标记跳到原页。阅读时按 `Ctrl+Alt+K` 回到论文库。 |
| 导出 Markdown | 点 **导出 MD**，再点 **复制导出路径**。文件含论文信息、笔记和分页面的引文、批注，不含整篇正文或本地路径。默认写入 `~/.local/share/zed-personal/paper-exports/`，同名文件自动编号。 |
| 比较论文 | 勾选 1 至 5 篇，点 **预览提问**。每篇取勾选时的命中页或首个有文字的页面，最多 2,000 字符。可选择论文序号和页码，点 **换用该页**，再修改问题。点 **生成 Codex 草稿** 后核对并手动发送。需要在未共享的本地项目配置 Codex。 |

### 本地索引与原件

- 文件内容相同的 PDF 共用一条记录，沿用 v0.6 的阅读进度、高亮、批注和笔记。原件移动后再导入即可更新路径，手工校对的信息会保留。内容变化后请重新导入，新版本单独建档。没有自动监控目录变化。
- **移出库** 需要二次确认，移除本地索引、分类和标签，保留 PDF 原件、阅读进度、笔记、标记及已导出的 Markdown。移除后重新导入相同原件可以再次关联笔记。
- 导入只处理显式选择的位置，跳过目录中的符号链接。单批最多 200 个 PDF、20,000 个目录项，单篇最多 256 MiB、1,000 页、8 MiB 提取文本。取消时保留已完成的记录。缺少文字层的 PDF 可以归类和记笔记，需要先做 OCR 才能搜索正文或摘取文字。
- 本地绝对路径、逐页正文和论文信息以明文存储在个人版数据目录的 `browser/library.sqlite3`，遵循 `XDG_DATA_HOME`。索引和检索均在本机完成。跨论文草稿仅使用问题、预览中的标题、页码和摘录。发送前请检查引文是否含有敏感信息。

## AI 科研助手与跨论文检索

按 `Ctrl+Alt+K` 打开[论文知识库](#论文知识库)，再点 **科研助手** 或按 `Ctrl+Shift+R`。这个组合键在普通网页中仍是忽略缓存刷新。

1. 在全部论文中检索，或先在论文库勾选 1–5 篇再限定范围。输入问题，例如「哪些论文比较了 PPO 的奖励函数和消融实验结果？」。**扩展检索** 可用本地中英术语表匹配同义词，点 **术语表** 自定义，例如 `强化学习 = reinforcement learning | RL`。
2. 检查命中原文，点 **查看原页** 跳转 PDF。最多勾选 5 页证据，同一篇可以选择多页。继续检索时保留选择，切换检索范围会清空选择。
3. 选择 **自定问答**、**单篇精读**、**多篇对比** 或 **研究空白**，点 **预览草稿**。草稿附标题、页码、摘录和引用要求。可在本机导出 Markdown，也可点 **生成 Codex 草稿**，到 AI 输入框复核后发送。使用 Codex 需要先配置外部代理。

检索在本机按问题中的关键词组匹配已索引的逐页正文，优先展示不同论文，按命中词组数量和出现次数排序。支持最多 300 字符的问题、12 组关键词，每轮展示至多 40 页，每篇最多 6 页，每段证据约 1,000 字符。图片扫描件需先做 OCR。检索结果是原文摘录，模型生成的结论仍需核对原页。术语表存入本地论文库，Markdown 保存在个人版数据目录的 `paper-exports/`。

## 论文阅读工作台

通过 `zed-personal` 启动，按 `Ctrl+Alt+U` 新建浏览器标签。按 `Ctrl+L` 输入本地 PDF 的绝对路径并回车。加载后点地址栏右侧的 **论文**，或按 `Ctrl+Alt+P`。在线论文请先下载到本地。点 **返回** 可回到普通 PDF 预览。

| 阅读操作 | 用法 |
| --- | --- |
| 翻页与缩放 | 输入页码后回车，或按 `Page Up` / `Page Down`。按 `Ctrl++`、`Ctrl+-` 缩放，`Ctrl+0` 适合宽度。 |
| 选文和翻译 | 单击选词，拖选一段或双击选取文字块，`Ctrl+C` 复制，`Esc` 取消。点 **选文翻译** 或 **整页双语**，在右侧对照原文与中文译文。可拖动分隔线调节宽度。 |
| 高亮与批注 | 选文后点 **高亮** 立即保存，或点 **批注** 填写说明并按 `Ctrl+S`。在右侧 **批注** 列表中点击标记可跳到原页和选区。点 **×** 再确认即可删除。 |
| 整篇笔记 | 点 **笔记** 输入多行文字，按 `Ctrl+S` 保存。重要内容请在退出前保存。在两个标签同时编辑时，若收到冲突提示，先复制未保存的内容，再点 **重新读取** 核对。 |
| 选文问 AI | 在未共享的本地项目中配置 Codex，选文后点 **问 AI** 或按 `Ctrl+Shift+A`。新草稿引用页码和选文，不附加文件名、路径或其他页。核对后手动发送。 |

### 本机存储与限制

工作台只读打开不超过 256 MiB 的本地 PDF。阅读页码、标记的引文、批注和笔记以明文保存在个人版数据目录的 `browser/library.sqlite3`，按文件内容的 SHA-256 识别。改名、移动或复制相同文件后，重新进入工作台会显示原来的记录。PDF 内容变化会生成独立记录。译文不会写入数据库。清空网页历史不会删除论文记录。

文字选择依赖 PDF 的文字层。扫描件需要先做 OCR。多栏、表格或公式的阅读顺序可能有误。单次翻译上限 24,000 字符，高亮、批注引文和 AI 选文上限 12,000 字符，单条批注上限 8,192 字符，整篇笔记上限 65,536 字符。

### 安装离线英译中

工作台使用 Poppler 解析 PDF。解析和翻译分别在无网络的 Bubblewrap 沙箱中运行。Ubuntu 24.04 可先安装下列依赖。只使用高亮、批注、笔记或 AI 草稿时，可跳过模型安装。

```sh
sudo apt install poppler-utils bubblewrap util-linux
```

模型安装脚本适用于 Linux x86_64、系统 CPython 3.12 和 [uv](https://docs.astral.sh/uv/)。在源码根目录执行一次，安装时需要联网，下载约 115 MiB，安装后约占 240 MiB。

```sh
./script/setup-paper-translator
```

脚本校验安装包和模型的 SHA-256，将依赖和数据放入个人版数据目录下的 `paper-translator/`，不会覆盖已有安装。使用 Argos Open Tech 打包的 [OPUS-MT 英译中 1.9](https://github.com/argosopentech/argospm-index/blob/main/index.json)，作者为 Jörg Tiedemann 和 Santhosh Thottingal，原模型采用 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)。安装时保留模型自带的 README。译文仅供辅助阅读，请对照原文核实专业术语、公式和数据。

## 编译和运行

按 [Linux 构建指南](docs/src/development/linux.md) 准备 Zed 的开发依赖。浏览器还需要 X11、系统 Python 3、PyGObject、GTK 3 和 WebKitGTK 4.1 接口。下载确认和网页选文需要 WebKitGTK 2.40 或更新版本。Ubuntu 24.04 可使用以下命令。

```sh
sudo apt install python3-gi gir1.2-gtk-3.0 gir1.2-webkit2-4.1 clang lld
./script/build-zed-personal
./script/zed-personal .
```

启动脚本优先运行 `target/release-fast/zed`，找不到时使用 `target/debug/zed`。本地开发可执行 `cargo build --locked -p zed --bin zed`，再用 `ZED_PERSONAL_BUILD=debug ./script/zed-personal .` 指定调试版。配置文件位于个人数据目录的 `config/settings.json`。

如需制作安装包，在 Ubuntu 24.04 x86_64 上准备 `patchelf`、`binutils`、`desktop-file-utils`、`dpkg-dev`、`zstd` 和 `cargo-about 0.8.2`。将 `LK_CUSTOM_WEBRTC` 指向构建所用的 WebRTC 库目录，或通过 `--webrtc-license` 提供对应的 LICENSE.md。

```bash
cargo install --locked cargo-about@0.8.2
./script/package-zed-personal --binary target/release-fast/zed --output-dir dist
(cd dist && sha256sum -c *.sha256)
python3 -B -m unittest discover -s script/personal -p 'test_*.py'
```

[Rust 端](crates/zed/src/zed/browser.rs) 将浏览器注册为工作区标签，控制显示区域和焦点。[WebKitGTK 端](crates/zed/src/zed/browser_webkit.py) 运行在单独进程中，通过标准输入输出与 Zed 通信。Python 源码编译时嵌入二进制，修改后也需要重新构建。[下载逻辑](crates/zed/src/zed/browser_downloads.py)、[论文索引](crates/zed/src/zed/paper_index.py)、[论文库数据](crates/zed/src/zed/paper_catalog.py)、[论文阅读](crates/zed/src/zed/browser_paper.py)、[翻译流程](crates/zed/src/zed/paper_translate.py) 和浏览器数据处理可以脱离图形环境单独测试。

```sh
python3 -B -m unittest discover -s crates/zed/src/zed -p 'test_*.py' -v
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

"""A standalone GTK window launched by Zed Personal on Linux."""
import base64
from dataclasses import asdict, dataclass
import fcntl
import ipaddress
import json
import os
from pathlib import Path
import re
import select
import shlex
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time


LOG_LIMIT = 4 * 1024 * 1024
SETTINGS_LIMIT = 512 * 1024
HOST = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,252}")
SSH = "/usr/bin/ssh"


class RemoteError(Exception):
    pass


def safe_text(value, limit):
    return isinstance(value, str) and len(value) <= limit and value.isprintable()


def check_path(value, absolute=False):
    if (not safe_text(value, 1024) or value.startswith("/") != absolute
            or any(part in ("", ".", "..") for part in value.lstrip("/").split("/"))
            or value.startswith("//")):
        raise RemoteError("项目请填绝对路径，项目内文件请填相对路径。不能包含空路径段、. 或 ..。")


@dataclass(frozen=True)
class Target:
    host: str
    port: str = ""
    project: str = ""
    log: str = ""

    def __post_init__(self):
        if not safe_text(self.host, 320):
            raise RemoteError("请输入 SSH 别名、主机名或 user@host。")
        user, separator, host = self.host.rpartition("@")
        if separator and not HOST.fullmatch(user):
            raise RemoteError("请检查 SSH 用户名。不要填写密码。")
        if not HOST.fullmatch(host):
            try:
                if "%" in host:
                    raise ValueError
                ipaddress.IPv6Address(host)
            except ValueError:
                raise RemoteError("请填写 SSH 别名或主机名，端口单独填写。") from None
        if not isinstance(self.port, str) or self.port and not (
            re.fullmatch("[0-9]{1,5}", self.port) and 1 <= int(self.port) <= 65535
        ):
            raise RemoteError("端口留空使用 SSH 配置，或填写 1 至 65535。")
        if self.project != "":
            check_path(self.project, absolute=True)
        if self.log != "":
            self.require_project()
            check_path(self.log)
            if not self.log.lower().endswith((".log", ".out", ".txt", ".err", ".jsonl")):
                raise RemoteError("日志支持 .log、.out、.txt、.err 或 .jsonl 文件。")

    def require_project(self):
        if not self.project:
            raise RemoteError("请填写远端项目的绝对路径。")

    def ssh(self, interactive=False):
        # Do not inherit a shared master connection, port forwards or automatic commands.
        args = [SSH, "-tt" if interactive else "-T", "-a", "-x", "-oClearAllForwardings=yes",
                "-oControlMaster=no", "-oControlPath=none", "-oPermitLocalCommand=no", "-oRemoteCommand=none",
                "-oUpdateHostKeys=no", "-oConnectTimeout=12", "-oConnectionAttempts=1",
                "-oForkAfterAuthentication=no", "-oStdinNull=no"]
        if interactive:
            args.append("-oStrictHostKeyChecking=ask")
        else:
            args.extend(["-oStrictHostKeyChecking=yes", "-oBatchMode=yes", "-oServerAliveInterval=8",
                         "-oServerAliveCountMax=2"])
        if self.port:
            args.extend(["-p", self.port])
        args.extend(["--", self.host])
        if not interactive:
            args.append("/usr/bin/python3 -I -B -u -")
        return args

    def command(self, script, arguments, checkpoint, option):
        self.require_project()
        check_path(script)
        if not script.endswith(".py") or not safe_text(arguments, 2048):
            raise RemoteError("请输入项目内的 Python 训练入口与单行参数。")
        try:
            tokens = ["python3", "-u", "./" + script, *shlex.split(arguments)]
        except ValueError:
            raise RemoteError("参数引号不匹配，请检查。") from None
        if checkpoint:
            check_path(checkpoint)
            if not re.fullmatch(r"--?[A-Za-z][A-Za-z0-9_-]{0,63}", option):
                raise RemoteError("请按项目要求填写续训选项，例如 --resume。")
            tokens.extend((option, "./" + checkpoint))
        command = f"cd -- {shlex.quote(self.project)} && {shlex.join(tokens)}"
        if self.log:
            command += " 2>&1 | " + shlex.join(["tee", "-a", "--", "./" + self.log])
        return command


def read_small(path, private):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return ""
    if (not stat.S_ISREG(info.st_mode) or info.st_size > SETTINGS_LIMIT
            or private and (info.st_uid != os.getuid() or info.st_mode & 0o077 or info.st_nlink != 1)):
        raise RemoteError("文件过大、权限异常或不是普通文件。")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        if not os.path.samestat(info, os.fstat(stream.fileno())):
            raise RemoteError("文件已变化，请刷新。")
        raw = stream.read(SETTINGS_LIMIT + 1)
    if len(raw) > SETTINGS_LIMIT:
        raise RemoteError("文件过大。")
    return raw.decode("utf-8")


def aliases(config):
    names = {}
    for line in read_small(config, False).splitlines():
        match = re.match(r"^\s*Host(?:\s*=\s*|\s+)(.+)$", line, re.I)
        if match:
            try:
                tokens = shlex.split(match.group(1), comments=True)
            except ValueError:
                continue
            for name in tokens:
                if HOST.fullmatch(name):
                    names[name] = None
                    if len(names) >= 256:
                        return list(names)
    return list(names)


class Profiles:
    def __init__(self, parent):
        if not parent.is_absolute() or parent.name != "zed-personal":
            raise RemoteError("请通过 zed-personal 启动后再收藏连接。")
        info = parent.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o022:
            raise RemoteError("个人版资料目录权限异常。")
        folder = parent / "ssh-training"
        folder.mkdir(mode=0o700, exist_ok=True)
        info = folder.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise RemoteError("连接目录须为当前用户独享的私有目录。")
        self.path = folder / "connections.json"
        self.saved = self.load()

    def load(self):
        try:
            raw = read_small(self.path, True)
            if not raw and not self.path.exists():
                return {}
            entries = json.loads(raw)
            if not isinstance(entries, list) or len(entries) > 100:
                raise ValueError
            targets = [Target(**entry) for entry in entries]
            if len({target.host for target in targets}) != len(entries):
                raise ValueError
            return {target.host: target for target in targets}
        except (TypeError, ValueError, RecursionError, RemoteError):
            raise RemoteError("收藏内容或权限异常，已停止读写。请检查 connections.json。") from None

    def change(self, host, target):
        flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open(self.path.parent / ".lock", flags, 0o600), "r+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            current = self.load()
            if current.get(host) != self.saved.get(host):
                raise RemoteError("另一窗口已修改该连接，请刷新后再保存。")
            if target is None:
                current.pop(host, None)
            else:
                current[host] = target
            data = json.dumps([asdict(item) for item in current.values()], ensure_ascii=False).encode()
            if len(current) > 100 or len(data) > SETTINGS_LIMIT:
                raise RemoteError("收藏已满，最多保存 100 个连接或 512 KiB。")
            with tempfile.NamedTemporaryFile(dir=self.path.parent, delete=False) as stream:
                temp = Path(stream.name)
                try:
                    stream.write(data)
                    stream.flush()
                    os.replace(temp, self.path)
                finally:
                    temp.unlink(missing_ok=True)
            self.saved = current


# The SSH command line is constant. Python receives data literals and this code only on stdin.
PROBE = r'''
import base64, csv, json, os, re, signal, stat, subprocess, time


def reply(**values):
    print("ZP11 " + json.dumps(values), flush=True)


def cpu_time():
    with open("/proc/stat") as stream:
        ticks = list(map(int, stream.readline().split()[1:9]))
    return sum(ticks), ticks[3] + ticks[4]


def system(previous):
    current = cpu_time()
    total = max(1, current[0] - previous[0])
    busy = min(100, max(0, 100 - (current[1] - previous[1]) * 100 / total))
    with open("/proc/meminfo") as stream:
        memory = {line.split()[0]: int(line.split()[1]) for line in stream}
    size = memory["MemTotal:"]
    used = size - memory.get("MemAvailable:", memory["MemFree:"])
    return current, "CPU  %.1f%%     /     内存  %.1f / %.1f GiB" % (busy, used / 1048576, size / 1048576)


def gpus():
    try:
        output = subprocess.check_output(
            ["/usr/bin/nvidia-smi", "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
             "--format=csv,noheader,nounits"], stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=2)
        rows = []
        for row in csv.reader(output.decode("utf-8", "replace").splitlines()[:16], skipinitialspace=True):
            if len(row) == 7:
                rows.append("GPU {}  {}    {}%    {} / {} MiB    {} °C    {} W".format(*row))
        if rows:
            return rows
    except (OSError, subprocess.SubprocessError, csv.Error):
        pass
    return ["GPU  未检测到 NVIDIA 设备或无法读取"]


def process_name(command):
    args = command.split(b"\0")
    launcher = os.path.basename(args[0])
    if re.fullmatch(rb"python[0-9.]*|bash|sh", launcher):
        for token in args[1:]:
            if token in (b"-c", b"-"):
                return
            if not token.startswith(b"-"):
                launcher = os.path.basename(token)
                break
    if launcher in (b"torchrun", b"accelerate", b"deepspeed") or re.fullmatch(
            rb"(?:\w+\.)*(?:train|pretrain|finetune|fine_tune|run_train)(?:[_0-9.-][\w.-]*)?", launcher, re.I):
        return launcher[:96].decode("ascii", "replace")


def jobs():
    if not project:
        return []
    found = []
    with os.scandir("/proc") as entries:
        for index, entry in enumerate(entries):
            if index >= 32768 or len(found) >= 16:
                break
            if not entry.name.isdigit():
                continue
            try:
                if entry.stat().st_uid != os.getuid():
                    continue
                cwd = os.readlink(entry.path + "/cwd")
                if cwd != project and not cwd.startswith(project + "/"):
                    continue
                with open(entry.path + "/cmdline", "rb") as stream:
                    name = process_name(stream.read(4096))
                if name:
                    found.append("PID %s  %s" % (entry.name, name))
            except OSError:
                continue
    return found


def read_log(full):
    parts = project.split("/")[1:] + log.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise PermissionError
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY
    folder = os.open("/", flags | os.O_DIRECTORY)
    try:
        for part in parts[:-1]:
            child = os.open(part, flags | os.O_DIRECTORY, dir_fd=folder)
            os.close(folder)
            folder = child
        info = os.stat(parts[-1], dir_fd=folder, follow_symlinks=False)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1:
            raise PermissionError
        with os.fdopen(os.open(parts[-1], flags, dir_fd=folder), "rb") as stream:
            opened = os.fstat(stream.fileno())
            if not os.path.samestat(info, opened) or opened.st_uid != os.getuid() or opened.st_nlink != 1:
                raise PermissionError
            if full:
                if info.st_size > limit:
                    raise OverflowError
                data = stream.read(info.st_size)
                if len(data) != info.st_size:
                    raise OSError
                return data
            stream.seek(max(0, info.st_size - 32768))
            return stream.read(32768).decode("utf-8", "replace")
    finally:
        os.close(folder)


def run():
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    if project and (not os.path.isdir(project) or os.path.realpath(project) != project):
        reply(error="请检查远端项目目录，须使用实际路径。")
        return
    if not download:
        previous = cpu_time()
        time.sleep(0.25)
    while True:
        note = "未指定日志文件"
        tail = ""
        if log:
            try:
                data = read_log(download)
                if download:
                    reply(file=base64.b64encode(data).decode("ascii"))
                    return
                tail, note = data, "最近 32 KiB"
            except OverflowError:
                reply(error="日志大于 4 MiB，请用其他方式取回。")
                return
            except FileNotFoundError:
                note = "日志文件尚不存在"
            except OSError:
                note = "无法读取日志，请检查权限、链接和文件类型"
        if download:
            reply(error=note)
            return
        previous, cpu = system(previous)
        reply(cpu=cpu, gpus=gpus(), jobs=jobs(), note=note, tail=tail)
        time.sleep(2)

'''


def payload(target, download):
    if download and not target.log:
        raise RemoteError("请先填写要取回的日志文件。")
    values = (target.project, target.log, download, LOG_LIMIT)
    return ("project, log, download, limit = " + ascii(values) + "\n" + PROBE + "\nrun()\n").encode("utf-8")


def clean(value, maximum, multiline=False):
    if not isinstance(value, str) or len(value) > maximum:
        raise RemoteError("远端返回的数据格式异常。")
    if multiline:
        value = re.sub(r"\x1b\[[0-9;]*m", "", value)
    return "".join(c for c in value if (multiline and c in "\n\t") or c.isprintable())


def decode_frame(raw, download):
    try:
        item = json.loads(raw)
        if "error" in item:
            raise RemoteError("远端提示 · " + clean(item["error"], 160))
        if download:
            data = base64.b64decode(item["file"], validate=True)
            if len(data) > LOG_LIMIT:
                raise RemoteError("日志文件超过 4 MiB。")
            return data
        for key in ("gpus", "jobs"):
            if not isinstance(item[key], list) or len(item[key]) > 16:
                raise ValueError
            item[key] = [clean(text, 256) for text in item[key]]
        return dict(cpu=clean(item["cpu"], 120), gpus=item["gpus"], jobs=item["jobs"],
                    note=clean(item["note"], 160), tail=clean(item["tail"], 32768, True))
    except (ValueError, TypeError, KeyError, RecursionError):
        raise RemoteError("远端返回的数据格式异常。") from None


def failure(details):
    if b"Host key verification failed" in details or b"HOST IDENTIFICATION HAS CHANGED" in details:
        return "主机指纹未知或已变化。请先在交互终端核验身份。"
    if b"Permission denied" in details:
        return "认证失败。监控需要已授权的 SSH 密钥或 ssh-agent。"
    if b"/usr/bin/python3" in details:
        return "无法运行远端采样，请检查 Linux 和 /usr/bin/python3。"
    return "SSH 连接已结束，请检查主机、端口与系统 SSH 配置。"


def frames(process, request, stop, download):
    pending = memoryview(request)
    os.set_blocking(process.stdin.fileno(), False)
    buffer = bytearray()
    details = bytearray()
    maximum = 6 * 1024 * 1024 if download else 256 * 1024
    deadline = time.monotonic() + 30
    while not stop.is_set():
        if time.monotonic() > deadline:
            raise RemoteError("等待远端响应超时。")
        readable, writable, _ = select.select([process.stdout], [process.stdin] if pending else [], [], .2)
        if writable:
            try:
                pending = pending[os.write(process.stdin.fileno(), pending):]
            except BrokenPipeError:
                pending = b""
            if not pending:
                process.stdin.close()
        if not readable:
            continue
        part = os.read(process.stdout.fileno(), 65536)
        if not part:
            raise RemoteError(failure(details + buffer[:8192]))
        buffer.extend(part)
        if len(buffer) > maximum:
            raise RemoteError("远端返回的数据过大。")
        while b"\n" in buffer:
            line, _, buffer = buffer.partition(b"\n")
            if not line.startswith(b"ZP11 "):
                details.extend(line + b"\n")
                if len(details) > 8192:
                    raise RemoteError(failure(details))
                continue
            yield decode_frame(line[5:], download)
            deadline = time.monotonic() + 30
            if download:
                return


def collect(target, stop, download, receive):
    request = payload(target, download)
    with subprocess.Popen(target.ssh(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          cwd="/", start_new_session=True) as process:
        try:
            for sample in frames(process, request, stop, download):
                if stop.is_set():
                    break
                receive(sample)
        finally:
            if process.poll() is None:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass


def save_log(folder, data):
    if len(data) > LOG_LIMIT or not folder.is_absolute():
        raise RemoteError("日志超过限制或目标目录无效。")
    descriptor, path = tempfile.mkstemp(prefix="remote-log-", suffix=".txt", dir=folder)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(data)
    except OSError:
        os.unlink(path)
        raise
    return path


class Session(threading.Thread):
    def __init__(self, target, folder=None):
        super().__init__(daemon=True)
        self.stop = threading.Event()
        self.target = target
        self.folder = folder
        self.latest = None
        self.message = ""

    def receive(self, sample):
        if self.folder is None:
            # Keep only the latest frame, including when GTK is displaying a modal dialog.
            self.latest = sample
        else:
            self.message = "日志已保存至 " + save_log(self.folder, sample)

    def run(self):
        try:
            collect(self.target, self.stop, self.folder is not None, self.receive)
        except RemoteError as error:
            self.message = str(error)
        except OSError:
            self.message = "无法启动 SSH、读取连接或保存文件，请检查本机环境。"


def terminal_command(target):
    for program, option in (("/usr/bin/gnome-terminal", "--"), ("/usr/bin/konsole", "-e"),
                            ("/usr/bin/xterm", "-e"), ("/usr/bin/x-terminal-emulator", "-e")):
        if os.access(program, os.X_OK):
            return [program, option, *target.ssh(interactive=True)]
    raise RemoteError("未找到终端，请复制 SSH 命令并在本机终端中运行。")


STYLE = b"""
window { background:#20242c; color:#dce3ec; }
box.card { background:#292f39; border-radius:8px; padding:14px; }
label { color:#ccd5e4; }
label.heading { font-size:20px; font-weight:600; color:#e6edf7; }
label.accent { color:#98c6ff; font-weight:600; }
label.note { color:#a4b1c4; font-size:13px; }
label.warning { color:#ffca95; }
entry, textview text { background:#1a1f28; color:#e3e9f4; caret-color:#8bbafb; }
entry { border:1px solid #404a59; border-radius:5px; box-shadow:none; padding:1px 8px; }
entry:focus { border-color:#79a7e3; }
button { padding:3px 12px; border-radius:5px; border:1px solid #424c5b;
 background:#303846; color:#e2e9f3; box-shadow:none; }
button:hover { background:#414e62; }
button.suggested-action { background:#365d8c; border-color:#4c76ac; }
button.suggested-action:hover { background:#416fa5; }
button:disabled, entry:disabled { background:#252a32; color:#9ca9b9; }
notebook, notebook stack { background:#292f39; border:0; }
notebook header { background:#20242c; border:0; }
notebook tab { padding:5px 14px; }
textview text selection, entry selection { background:#35537c; color:white; }
"""


def box(vertical=False, spacing=9):
    return Gtk.Box(orientation=Gtk.Orientation.VERTICAL if vertical else Gtk.Orientation.HORIZONTAL,
                   spacing=spacing)


def add(parent, widget, stretch=False):
    parent.pack_start(widget, stretch, stretch, 0)
    return widget


def label(parent, text, style="note", stretch=False):
    widget = Gtk.Label(label=text, xalign=0)
    widget.get_style_context().add_class(style)
    if stretch:
        widget.set_ellipsize(Pango.EllipsizeMode.END)
    return add(parent, widget, stretch)


def entry(parent, hint, width=0):
    widget = Gtk.Entry(placeholder_text=hint, width_chars=width or 14)
    widget.set_max_length(2048)
    return add(parent, widget, not width)


def text_area(parent, minimum):
    scroller = Gtk.ScrolledWindow()
    scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
    scroller.set_min_content_height(minimum)
    view = Gtk.TextView(editable=False, monospace=True, wrap_mode=Gtk.WrapMode.WORD_CHAR,
                        left_margin=12, right_margin=12, top_margin=10, bottom_margin=10)
    scroller.add(view)
    add(parent, scroller, True)
    return view


class TrainingWindow:
    def __init__(self, parent):
        self.parent = parent
        self.profiles = None
        self.monitor = None
        self.transfer = None
        self.shown = None
        self.last_sample = None
        self.window = Gtk.Window(title="SSH 远程训练 · Zed Personal")
        self.window.set_default_size(1000, 730)
        self.window.set_position(Gtk.WindowPosition.CENTER)
        self.window.connect("destroy", self.close)
        self.window.connect("key-press-event", self.shortcut)
        layout = box(True, 12)
        layout.set_border_width(18)
        self.window.add(layout)
        header = add(layout, box())
        label(header, "SSH 远程训练", "heading", True)
        self.status = label(header, "未连接", "accent")

        panel = add(layout, box(True))
        panel.get_style_context().add_class("card")
        self.server = add(panel, box())
        label(self.server, "主机")
        self.hosts = add(self.server, Gtk.ComboBoxText.new_with_entry(), True)
        self.host = self.hosts.get_child()
        self.host.set_placeholder_text("SSH 别名或 user@host")
        self.host.set_max_length(320)
        label(self.server, "端口")
        self.port = entry(self.server, "默认", 6)
        self.button(self.server, "收藏", self.save)
        self.button(self.server, "移除", self.remove)
        self.button(self.server, "刷新", self.refresh)
        self.paths = add(panel, box())
        label(self.paths, "项目")
        self.project = entry(self.paths, "远端绝对路径，留空仅查看资源")
        label(self.paths, "日志")
        self.log = entry(self.paths, "可选，例如 logs/train.log")
        actions = add(panel, box())
        self.watch = self.button(actions, "开始监控", self.toggle, True)
        self.button(actions, "打开交互终端", self.terminal)
        self.button(actions, "复制 SSH 命令", self.copy_ssh)
        label(actions, "仅手动连接   ·   监控使用已核验的 SSH 密钥连接", stretch=True)
        self.fetch = self.button(actions, "取回日志", self.download)

        tabs = add(layout, Gtk.Notebook(), True)
        monitor = box(True)
        monitor.set_border_width(14)
        tabs.append_page(monitor, Gtk.Label(label="资源与日志"))
        self.cpu = label(monitor, "连接后显示 CPU、内存与 NVIDIA GPU", "accent")
        self.resources = text_area(monitor, 68)
        line = add(monitor, box())
        self.note = label(line, "选择项目内的日志，连接后查看最新输出。", stretch=True)
        self.pause = add(line, Gtk.CheckButton(label="暂停跟随"))
        self.pause.connect("toggled", self.pause_changed)
        self.tail = text_area(monitor, 124)
        drafts = box(True, 12)
        drafts.set_border_width(14)
        tabs.append_page(drafts, Gtk.Label(label="训练与续训"))
        label(drafts, "生成 Bash 命令   ·   不会自动执行", "accent")
        line = add(drafts, box())
        label(line, "训练入口")
        self.script = entry(line, "项目内相对路径", 24)
        self.script.set_text("train.py")
        label(line, "训练参数")
        self.arguments = entry(line, "例如 --epochs 50 --batch-size 64")
        line = add(drafts, box())
        label(line, "续训选项")
        self.option = entry(line, "按训练脚本填写", 24)
        self.option.set_text("--resume")
        label(line, "恢复权重")
        self.checkpoint = entry(line, "可选，项目内相对路径，例如 weights/model_10.pt")
        self.preview = text_area(drafts, 90)
        label(drafts, "请在远端终端中核对并手动执行。填写日志后将用 tee 追加写入，请先确认父目录和文件。")
        line = add(drafts, box())
        self.button(line, "复制训练命令", self.copy_draft, True)
        label(line, "项目环境需自行激活。长任务建议先进入 tmux 会话。")
        self.message = label(layout, "选择或填写主机。首次连接请先在交互终端核对主机指纹。", "warning")
        self.message.set_ellipsize(Pango.EllipsizeMode.END)
        self.hosts.connect("changed", self.choose)
        for field in (self.host, self.port, self.project, self.log, self.script, self.arguments,
                      self.option, self.checkpoint):
            field.connect("changed", self.render_command)
        self.render_command()
        self.refresh()
        GLib.timeout_add(200, self.update)
        self.window.show_all()

    def button(self, parent, title, callback, primary=False):
        widget = Gtk.Button(label=title)
        if primary:
            widget.get_style_context().add_class("suggested-action")

        def clicked(_):
            try:
                callback()
            except RemoteError as error:
                self.notice(str(error))
            except OSError:
                self.notice("操作失败，请检查本机命令、文件权限或其他窗口的修改。")

        widget.connect("clicked", clicked)
        return add(parent, widget)

    def notice(self, text):
        self.message.set_text(text)
        self.message.set_tooltip_text(text)

    def confirm(self, action, details):
        dialog = Gtk.MessageDialog(transient_for=self.window, modal=True, destroy_with_parent=True,
                                   message_type=Gtk.MessageType.QUESTION, text=action)
        dialog.format_secondary_text(details)
        dialog.add_button("取消", Gtk.ResponseType.CANCEL)
        dialog.add_button("确认", Gtk.ResponseType.OK)
        dialog.set_default_response(Gtk.ResponseType.CANCEL)
        result = dialog.run()
        dialog.destroy()
        return result == Gtk.ResponseType.OK

    def refresh(self):
        self.profiles = None
        try:
            self.profiles = Profiles(self.parent)
        except (RemoteError, OSError) as error:
            self.notice(str(error) if isinstance(error, RemoteError) else "无法读取收藏。")
        names = list(self.profiles.saved) if self.profiles else []
        try:
            names.extend(aliases(Path.home() / ".ssh/config"))
        except (OSError, RemoteError, UnicodeError):
            self.notice("无法读取 ~/.ssh/config，可以手动输入 SSH 别名。")
        current = self.host.get_text()
        self.hosts.remove_all()
        for host in dict.fromkeys(names):
            self.hosts.append_text(host)
        self.host.set_text(current)

    def choose(self, widget):
        if widget.get_active() < 0:
            return
        target = self.profiles.saved.get(widget.get_active_text()) if self.profiles else None
        self.port.set_text(target.port if target else "")
        self.project.set_text(target.project if target else "")
        self.log.set_text(target.log if target else "")

    def target(self):
        project = self.project.get_text().strip()
        if project:
            project = project.rstrip("/") or "/"
        return Target(self.host.get_text().strip(), self.port.get_text().strip(), project, self.log.get_text().strip())

    def endpoint(self):
        return Target(self.host.get_text().strip(), self.port.get_text().strip())

    def change(self, deleting):
        if not self.profiles:
            raise RemoteError("收藏不可用，请检查个人版目录并刷新。")
        target = self.endpoint() if deleting else self.target()
        saved = self.profiles.saved.get(target.host)
        if deleting and not saved:
            raise RemoteError("只能移除本地收藏，不会修改 ~/.ssh/config。")
        if saved and not self.confirm("移除收藏" if deleting else "更新收藏", target.host):
            return
        self.profiles.change(target.host, None if deleting else target)
        self.refresh()
        self.notice("已移除本地收藏。" if deleting else "连接已收藏在本机。")

    def save(self):
        self.change(False)

    def remove(self):
        self.change(True)

    def command(self):
        return self.target().command(self.script.get_text().strip(), self.arguments.get_text(),
                                     self.checkpoint.get_text().strip(), self.option.get_text().strip())

    def render_command(self, *_):
        try:
            text = self.command()
        except RemoteError as error:
            text = str(error)
        self.preview.get_buffer().set_text(text)

    def copy(self, text):
        clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
        clipboard.set_text(text, -1)
        clipboard.store()
        self.notice("已复制命令，请核对后手动执行。")

    def copy_draft(self):
        self.copy(self.command())

    def copy_ssh(self):
        self.copy(shlex.join(self.endpoint().ssh(interactive=True)))

    def terminal(self):
        target = self.endpoint()
        command = terminal_command(target)
        if self.confirm("打开独立 SSH 终端", self.describe(target) + "\n请在终端核对指纹。关闭监控窗口不会结束终端。"):
            process = subprocess.Popen(command, cwd="/", stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL, start_new_session=True)
            threading.Thread(target=process.wait, daemon=True).start()
            self.notice("已请求打开独立终端，登录后请自行切换到项目目录。")

    def describe(self, target):
        return target.host + "   ·   " + ("端口 " + target.port if target.port else "使用 SSH 配置端口")

    def toggle(self):
        if self.monitor:
            self.monitor.stop.set()
            self.watch.set_sensitive(False)
            return
        target = self.target()
        scope = "仅查看 CPU、内存与 GPU"
        if target.project:
            scope = "训练进程  " + target.project
        if target.log:
            scope += "\n日志  " + target.log
        details = (self.describe(target) + "\n" + scope +
                   "\n\n在远端运行只读 Python 采样，约每 2 秒更新一次，直到断开。")
        if self.confirm("开始远程监控", details):
            self.pause.set_active(False)
            self.monitor = Session(target)
            self.monitor.start()
            self.watch.set_label("断开监控")
            self.status.set_text("正在连接")
            self.notice("正在核验主机与身份，监控不会执行训练命令。")
            self.lock_fields()

    def download(self):
        if self.transfer:
            self.transfer.stop.set()
            self.fetch.set_sensitive(False)
            return
        target = self.target()
        target.require_project()
        if not target.log:
            raise RemoteError("请填写项目内的日志文件。")
        chooser = Gtk.FileChooserDialog(title="选择保存目录", transient_for=self.window,
                                        action=Gtk.FileChooserAction.SELECT_FOLDER, local_only=True,
                                        destroy_with_parent=True)
        chooser.add_button("取消", Gtk.ResponseType.CANCEL)
        chooser.add_button("选择", Gtk.ResponseType.OK)
        path = chooser.get_filename() if chooser.run() == Gtk.ResponseType.OK else None
        chooser.destroy()
        if not path:
            return
        details = f"{self.describe(target)}\n{target.project}/{target.log}\n\n另建只读 SSH 连接，最多 4 MiB。\n保存为新文本文件到 {path}"
        if self.confirm("取回完整日志", details):
            self.transfer = Session(target, Path(path))
            self.transfer.start()
            self.fetch.set_label("取消取回")
            self.notice("正在取回日志。")
            self.lock_fields()

    def lock_fields(self):
        for panel in (self.paths, self.server):
            panel.set_sensitive(not (self.monitor or self.transfer))

    def pause_changed(self, *_):
        if not self.pause.get_active():
            self.last_sample = None

    def display(self, sample):
        self.status.set_text("已连接   ·   " + time.strftime("%H:%M:%S"))
        if self.last_sample is None and self.shown is None:
            self.notice("监控中。暂停跟随时仍会采样。断开不会停止远端训练。")
        self.cpu.set_text(sample["cpu"])
        jobs = sample["jobs"] or ["未发现当前账号在项目内的常见训练进程"]
        if not self.monitor.target.project:
            jobs = ["仅查看资源，指定远端项目后可查看训练进程。"]
        self.resources.get_buffer().set_text("\n".join(sample["gpus"] + ["    ·    ".join(jobs)]))
        self.note.set_text("   ·   ".join(filter(None, (sample["note"], self.monitor.target.log))))
        if not self.pause.get_active() and sample["tail"] != self.shown:
            self.shown = sample["tail"]
            buffer = self.tail.get_buffer()
            buffer.set_text(self.shown)
            buffer.place_cursor(buffer.get_end_iter())
            self.tail.scroll_mark_onscreen(buffer.get_insert())

    def update(self):
        if self.transfer and not self.transfer.is_alive():
            self.notice(self.transfer.message or "已取消取回。")
            self.transfer = None
            self.fetch.set_label("取回日志")
            self.fetch.set_sensitive(True)
            self.lock_fields()
        if self.monitor and not self.monitor.is_alive():
            self.notice("已断开监控。" if self.monitor.stop.is_set() else self.monitor.message)
            self.monitor = None
            self.shown = None
            self.last_sample = None
            self.status.set_text("未连接")
            self.watch.set_label("开始监控")
            self.watch.set_sensitive(True)
            self.cpu.set_text("连接后显示 CPU、内存与 NVIDIA GPU")
            self.note.set_text("断开时清除本窗口的监控内容。")
            self.resources.get_buffer().set_text("")
            self.tail.get_buffer().set_text("")
            self.lock_fields()
        if self.monitor and self.monitor.latest is not None:
            sample = self.monitor.latest
            if sample is not self.last_sample:
                self.display(sample)
                self.last_sample = sample
        return True

    def shortcut(self, _, event):
        modifiers = event.state & Gtk.accelerator_get_default_mod_mask()
        if event.keyval in (Gdk.KEY_w, Gdk.KEY_q) and modifiers == Gdk.ModifierType.CONTROL_MASK:
            self.window.destroy()
            return True
        return False

    def parent_event(self, _, condition):
        if condition & GLib.IO_IN:
            try:
                message = os.read(0, 4096)
            except OSError:
                message = b""
            if message:
                if b"p" in message:
                    self.window.present()
                return True
        self.window.destroy()
        return False

    def close(self, *_):
        for session in (self.monitor, self.transfer):
            if session:
                session.stop.set()
        Gtk.main_quit()


def main():
    global Gtk, Gdk, GLib, Pango
    os.umask(0o077)
    try:
        import gi
        gi.require_version("Gtk", "3.0")
        gi.require_version("Gdk", "3.0")
        from gi.repository import Gtk, Gdk, GLib, Pango
    except (ImportError, ValueError):
        sys.exit("SSH 远程训练需要系统 Python 3、PyGObject 和 GTK 3。")
    if not Gtk.init_check()[0]:
        sys.exit("无法打开 SSH 远程训练窗口，请检查桌面显示服务。")
    Gtk.Settings.get_default().set_property("gtk-application-prefer-dark-theme", True)
    style = Gtk.CssProvider()
    style.load_from_data(STYLE)
    Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), style, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
    window = TrainingWindow(Path(sys.argv[1]))
    if "--watch-parent" in sys.argv[2:]:
        conditions = GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR | GLib.IO_NVAL
        GLib.io_add_watch(0, GLib.PRIORITY_DEFAULT, conditions, window.parent_event)
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGTERM, window.window.destroy)
    Gtk.main()
    for session in (window.monitor, window.transfer):
        if session:
            session.join(timeout=1)


if __name__ == "__main__":
    main()

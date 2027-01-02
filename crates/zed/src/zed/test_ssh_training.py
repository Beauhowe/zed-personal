"""Offline tests. All SSH calls are intercepted before process creation."""
import ast
import base64
from contextlib import nullcontext
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
from types import SimpleNamespace
import unittest
from unittest import mock

import ssh_training as ssh
from ssh_training import Profiles, RemoteError, Target


class TargetTest(unittest.TestCase):
    def test_args_do_not_invoke_remote_shell_with_supplied_text(self):
        path = "/data/my experiments/$(x);' hello"
        log = "logs/模型 $HOME ' & `cmd`.log"
        target = Target("research@cluster-2", "2300", path, log)
        args = target.ssh()
        self.assertEqual(args[-5:], ["-p", "2300", "--", target.host, "/usr/bin/python3 -I -B -u -"])
        self.assertIn("-oStrictHostKeyChecking=yes", args)
        self.assertIn("-oBatchMode=yes", args)
        for flag in ("-a", "-x", "-oClearAllForwardings=yes", "-oPermitLocalCommand=no", "-oControlPath=none"):
            self.assertIn(flag, args)
        self.assertNotIn(path, " ".join(args))
        statement = ast.parse(ssh.payload(target, False)).body[0]
        self.assertEqual(ast.literal_eval(statement.value), (path, log, False, ssh.LOG_LIMIT))
        self.assertEqual(Target("user@2001:db8::2").ssh(True)[-2:], ["--", "user@2001:db8::2"])
        self.assertIn("-oStrictHostKeyChecking=ask", target.ssh(True))
        self.assertNotIn("-oBatchMode=yes", target.ssh(True))
        with mock.patch("os.access", return_value=False), self.assertRaises(RemoteError):
            ssh.terminal_command(target)

    def test_reject_options_passwords_paths_and_invalid_ports(self):
        for host in ("", "-V", "-oProxyCommand=id", "host -oFoo", "ssh://host", "a@b@c",
                     "foo$USER", "me:secret@host", "foo@-host", "me@host:22", "h\u202eg", "h\nid", "h%p"):
            with self.subTest(host=host), self.assertRaises(RemoteError):
                Target(host)
        for port in ("22;id", "65536", "0", "-2", 22, "∞"):
            with self.subTest(port=port), self.assertRaises(RemoteError):
                Target("gpu", port)
        for path in ("/", "//logs", "/usr/../root", "project", "/work//logs", "/x\x00"):
            with self.subTest(path=path), self.assertRaises(RemoteError):
                Target("gpu", project=path)
        for log in ("/secret.log", "dir/../x.log", "x.pt", ".ssh/config", "logs/./y.log"):
            with self.subTest(log=log), self.assertRaises(RemoteError):
                Target("gpu", project="/project", log=log)
        with self.assertRaises(RemoteError):
            Target("gpu", log="test.log")
        with self.assertRaises(RemoteError):
            ssh.payload(Target("gpu", project="/data"), True)

    def test_draft_is_explicit_quoted_and_relative_to_project(self):
        target = Target("gpu", project="/data/a b", log="logs/a ; b.log")
        draft = target.command("tools/train.py", "--tag '$(id); whoami'", "model 1.pt", "--resume")
        self.assertEqual(shlex.split(draft),
                         ["cd", "--", "/data/a b", "&&", "python3", "-u", "./tools/train.py", "--tag",
                          "$(id); whoami", "--resume", "./model 1.pt", "2>&1", "|", "tee", "-a", "--",
                          "./logs/a ; b.log"])
        self.assertIn("'$(id); whoami'", draft)
        for fields in (("../x.py", "", "", ""), ("x.sh", "", "", ""), ("x.py", "'", "", ""),
                       ("x.py", "a\nb", "", ""), ("x.py", "", "../x.pt", "--resume"),
                       ("x.py", "", "x.pt", "--resume;uname")):
            with self.subTest(fields=fields), self.assertRaises(RemoteError):
                target.command(*fields)


class LocalFiles(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.profile = self.root / "zed-personal"
        self.profile.mkdir(mode=0o700)

    def test_aliases_ignore_directives_options_and_patterns(self):
        config = self.root / "config"
        config.write_text('Host gpu1 gpu2 # comment\nInclude elsewhere\nHost = "cpu"\nHost * *.corp !bad\n'
                          '  HostName nope\nMatch exec "false"\nhost gpu1 -V\nHost=entry\n')
        self.assertEqual(ssh.aliases(config), ["gpu1", "gpu2", "cpu", "entry"])
        link = self.root / "link"
        link.symlink_to(config)
        with self.assertRaises(RemoteError):
            ssh.aliases(link)

    def test_private_profiles_updates_and_no_lost_writes(self):
        first = Profiles(self.profile)
        other = Profiles(self.profile)
        target = Target("compute", project="/data/run", log="runner.log")
        first.change(target.host, target)
        self.assertFalse(first.path.stat().st_mode & 0o077)
        self.assertFalse(first.path.parent.stat().st_mode & 0o077)
        self.assertEqual(Profiles(self.profile).saved, {target.host: target})
        with self.assertRaises(RemoteError):
            other.change(target.host, None)
        other.change("gpu2", Target("gpu2"))
        first.change(target.host, None)
        self.assertEqual(Profiles(self.profile).saved, {"gpu2": Target("gpu2")})

    def test_reject_unsafe_profiles(self):
        path = Profiles(self.profile).path
        for value in ("", "[null]", "{", '[{"host":"-V"}]', '[{"host":"gpu","log":null}]'):
            path.write_text(value)
            path.chmod(0o600)
            with self.assertRaises(RemoteError):
                Profiles(self.profile)
        path.unlink()
        path.symlink_to(self.root / "other")
        with self.assertRaises(RemoteError):
            Profiles(self.profile)
        with self.assertRaises(RemoteError):
            Profiles(self.root)

    def test_log_exports_are_new_private_files_only(self):
        first = Path(ssh.save_log(self.root, b"first"))
        second = Path(ssh.save_log(self.root, b"second"))
        self.assertNotEqual(first, second)
        self.assertFalse(first.stat().st_mode & 0o077)
        self.assertEqual(first.read_bytes(), b"first")
        self.assertEqual(second.read_bytes(), b"second")


class ProbeTest(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.project = self.root / "project"
        self.project.mkdir()
        self.log = self.project / "result.log"
        self.probe = dict(project=str(self.project), log="result.log", limit=65536)
        exec(ssh.PROBE, self.probe)

    def test_tail_rotation_and_download_limit(self):
        read = self.probe["read_log"]
        with self.assertRaises(FileNotFoundError):
            read(False)
        self.log.write_bytes(b"x" * 50000 + b"new")
        self.assertEqual(read(False), "x" * (32768 - 3) + "new")
        self.assertEqual(read(True), self.log.read_bytes())
        self.log.rename(self.project / "previous")
        self.log.write_bytes(b"changed")
        self.assertEqual(read(False), "changed")
        self.log.write_bytes(b"x" * 65537)
        with self.assertRaises(OverflowError):
            read(True)

    def test_links_and_fifo_are_not_read(self):
        other = self.root / "other.log"
        other.write_text("restricted")
        for make in (lambda: self.log.symlink_to(other), lambda: os.link(other, self.log),
                     lambda: os.mkfifo(self.log)):
            make()
            with self.assertRaises(OSError):
                self.probe["read_log"](True)
            self.log.unlink()
        (self.project / "redirect").symlink_to(self.root, target_is_directory=True)
        for log in ("redirect/other.log", "../other.log", str(other)):
            self.probe["log"] = log
            with self.assertRaises(OSError):
                self.probe["read_log"](False)

    def test_download_program_runs_isolated_with_only_the_selected_path(self):
        folder = self.project / "实验 $(x); 'A'"
        folder.mkdir()
        file = folder / "first.log"
        file.write_bytes("标题\n".encode() + b"\x00raw")
        target = Target("dummy.invalid", project=str(self.project), log="实验 $(x); 'A'/first.log")
        result = subprocess.run([sys.executable, "-I", "-B", "-u", "-"], cwd=self.project,
                                input=ssh.payload(target, True), capture_output=True, check=True, timeout=4)
        self.assertTrue(result.stdout.startswith(b"ZP11 "))
        self.assertEqual(ssh.decode_frame(result.stdout[5:], True), file.read_bytes())
        self.assertEqual(list(folder.iterdir()), [file])

    def test_no_monitor_writes_and_partial_data_survives_rotation(self):
        samples = []
        self.probe.update(download=False, reply=lambda **data: samples.append(data), jobs=lambda: [],
                          gpus=lambda: ["sample"], cpu_time=lambda: (1, 1),
                          system=lambda _: ((2, 2), "sample"))
        def sleep(delay):
            if delay != 2:
                return
            if len(samples) == 1:
                self.log.write_text("new line")
            else:
                raise StopIteration
        with mock.patch("signal.signal"), mock.patch("time.sleep", side_effect=sleep), self.assertRaises(StopIteration):
            self.probe["run"]()
        self.assertEqual([frame["tail"] for frame in samples], ["", "new line"])
        self.assertEqual(list(self.project.iterdir()), [self.log])

    def test_only_training_basenames_from_this_project(self):
        entries = []
        for index, (cwd, command) in enumerate([
                (self.project, b"python3\0-u\0scripts/train.py\0--secret\0abc"),
                (self.project, b"bash\0-c\0python train.py"), (self.project, b"python\0eval.py"),
                (self.root, b"python\0train.py"), (self.project, b"torchrun\0train.py")]):
            folder = self.root / str(index)
            folder.mkdir()
            (folder / "cwd").symlink_to(cwd)
            (folder / "cmdline").write_bytes(command)
            entries.append(SimpleNamespace(name=str(index), path=str(folder), stat=folder.stat))
        with mock.patch("os.scandir", return_value=nullcontext(entries)):
            self.assertEqual(self.probe["jobs"](), ["PID 0  train.py", "PID 4  torchrun"])

    def test_no_project_means_no_process_scan(self):
        header = ast.parse(ssh.payload(Target("gpu"), False)).body[0]
        self.assertEqual(ast.literal_eval(header.value)[:2], ("", ""))
        self.probe["project"] = ""
        with mock.patch("os.scandir", side_effect=AssertionError("unexpected process scan")):
            self.assertEqual(self.probe["jobs"](), [])

    def test_synthetic_resource_values(self):
        def read(path):
            return io.StringIO({"/proc/stat": "cpu 12 0 8 20 0 0 0 0\n",
                                "/proc/meminfo": "MemTotal: 2097152 kB\nMemFree: 512 kB\nMemAvailable: 1048576 kB\n"}[path])
        with mock.patch("builtins.open", side_effect=read):
            ticks, text = self.probe["system"]((20, 10))
        self.assertEqual(ticks, (40, 20))
        self.assertIn("50.0%", text)
        self.assertIn("1.0 / 2.0 GiB", text)
        gpu = b"0, Model-A, 46, 900, 1024, 51, 122.5\n1, Model-B, 70, 1500, 2048, 60, 141\n"
        with mock.patch("subprocess.check_output", return_value=gpu):
            self.assertEqual(len(self.probe["gpus"]()), 2)
        with mock.patch("subprocess.check_output", side_effect=FileNotFoundError):
            self.assertIn("NVIDIA", self.probe["gpus"]()[0])


class TransportTest(unittest.TestCase):
    def fake(self, body, download=False):
        popen = subprocess.Popen
        stop = threading.Event()
        results = []

        def local(args, **options):
            self.assertEqual(args[0], "/usr/bin/ssh")
            self.assertNotIn("shell", options)
            return popen([sys.executable, "-I", "-B", "-u", "-c",
                          "import sys,time\nassert b'def jobs()' in sys.stdin.buffer.read()\n" + body], **options)

        def receive(data):
            results.append(data)
            stop.set()

        with mock.patch("ssh_training.subprocess.Popen", side_effect=local):
            ssh.collect(Target("dummy.invalid", project="/data", log="a.log"), stop, download, receive)
        return results

    def test_valid_frame_cancellation_and_retrieval(self):
        frame = dict(cpu="cpu", gpus=["gpu"], jobs=["train.py"], note="tail", tail="\x1b[31mOK\u202e\n")
        record = "ZP11 " + json.dumps(frame)
        results = self.fake(f"print('banner')\nprint({record!r})\ntime.sleep(30)")
        self.assertEqual(results[0]["tail"], "OK\n")
        record = "ZP11 " + json.dumps({"file": base64.b64encode(b"sample\x00").decode()})
        self.assertEqual(self.fake(f"print({record!r})", True), [b"sample\x00"])

    def test_no_response_times_out_and_reaps_child(self):
        with mock.patch("ssh_training.time.monotonic", side_effect=[0, 31]), self.assertRaisesRegex(RemoteError, "超时"):
            self.fake("time.sleep(30)")

    def test_reject_ssh_errors_and_bad_frames(self):
        with self.assertRaisesRegex(RemoteError, "指纹"):
            self.fake("print('Host key verification failed.')")
        with self.assertRaisesRegex(RemoteError, "过大"):
            self.fake("print('X' * 300000)")
        for frame in (b"{}", b"null", b'[1]', b"{", b'{"tail": 1}', b'{"error":"no access"}'):
            with self.subTest(frame=frame), self.assertRaises(RemoteError):
                ssh.decode_frame(frame, False)
        with self.assertRaises(RemoteError):
            ssh.decode_frame(b'{"file":"!/=="}', True)


if __name__ == "__main__":
    unittest.main()

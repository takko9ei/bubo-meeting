"""Run a benchmark child with bounded diagnostic tails and its own process group."""
import os
import platform
import re
import signal
import subprocess
import tempfile
import time
from dataclasses import dataclass

TAIL_BYTES = 4096


@dataclass
class Output:
    stdout: bytes
    stdout_tail: str
    stderr_tail: str
    stderr_head: str
    returncode: int
    peak_rss_bytes: int

    @property
    def diagnostics(self):
        return {
            "returncode": self.returncode, "peak_rss_bytes": self.peak_rss_bytes,
            "stderr_tail": self.stderr_tail, "stdout_tail": self.stdout_tail,
        }


class StageError(Exception):
    def __init__(self, reason, output=None):
        super().__init__(reason)
        self.output = output

    def failure(self, private=False):
        result = {"status": "failed", "reason": str(self)}
        if self.output is None:
            return result
        result["returncode"] = self.output.returncode
        result["peak_rss_bytes"] = self.output.peak_rss_bytes
        if not private:
            result.update(self.output.diagnostics)
            lines = [line.strip() for line in
                     (self.output.stdout_tail + "\n" + self.output.stderr_tail).splitlines() if line.strip()]
            errors = [line for line in lines if re.search(r"error|fail|fatal|killed|exception", line, re.I)]
            if lines:
                result["reason"] += " · " + (errors or lines)[-1][:350]
        return result


def tail(stream):
    size = stream.seek(0, os.SEEK_END)
    stream.seek(max(0, size - TAIL_BYTES))
    return stream.read().decode("utf-8", errors="replace").strip()


def kill_group(pid):
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def command(args, stage, *, timeout, env=None, stdin=None, capture=False, guard=None):
    # Files keep a verbose or blocked child from filling OS pipes or consuming parent RAM.
    with (tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr,
          tempfile.TemporaryFile() as input_file):
        if stdin is not None:
            input_file.write(stdin)
            input_file.seek(0)
        try:
            process = subprocess.Popen(
                args, env=env, cwd=env.get("TMPDIR") if env else None,
                stdin=input_file if stdin is not None else subprocess.DEVNULL,
                stdout=stdout, stderr=stderr, start_new_session=True,
            )
        except OSError as error:
            raise StageError(f"{stage}：无法启动子进程（{error.strerror}）") from None

        deadline = time.monotonic() + timeout
        next_check = 0.0
        reason = None
        try:
            while True:
                pid, status, usage = os.wait4(process.pid, os.WNOHANG)
                if pid:
                    break
                now = time.monotonic()
                if now >= deadline:
                    reason = f"超时（{timeout} 秒）"
                    break
                if guard and now >= next_check:
                    reason = guard(process.pid)
                    if reason:
                        break
                    next_check = now + 2
                time.sleep(min(0.05, deadline - now))
        except BaseException:
            kill_group(process.pid)
            _, status, _ = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(status)
            raise
        if reason:
            kill_group(process.pid)
            _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)

        stdout_tail, stderr_tail = tail(stdout), tail(stderr)
        stdout.seek(0)
        stderr.seek(0)
        output = Output(
            stdout.read(16 * 1024 * 1024 + 1) if capture else b"",
            stdout_tail, stderr_tail, stderr.read(8192).decode("utf-8", errors="replace"), process.returncode,
            usage.ru_maxrss * (1 if platform.system() == "Darwin" else 1024),
        )
        if reason:
            raise StageError(f"{stage}：{reason}", output)
        if process.returncode:
            kill_group(process.pid)
            label = f"进程退出码 {process.returncode}"
            if process.returncode < 0:
                label += f"（{signal.Signals(-process.returncode).name}）"
            raise StageError(f"{stage}：{label}", output)
        if len(output.stdout) > 16 * 1024 * 1024:
            raise StageError(f"{stage}：标准输出超过 16 MiB", output)
        return output

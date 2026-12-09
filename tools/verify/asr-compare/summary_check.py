"""Optional, isolated Codex smoke check with only bundled public reference text."""
import json
import platform
import re
import subprocess
import tempfile
from pathlib import Path

from runner import StageError, command, tail

MIB = 1024 * 1024
MIN_HEADROOM = 512 * MIB
MAX_GROUP_RSS = 1024 * MIB
SEGMENT_TIMEOUT = 180


def query(*args):
    try:
        return subprocess.check_output(args, stderr=subprocess.DEVNULL, text=True, timeout=2)
    except (OSError, subprocess.SubprocessError):
        return ""


def memory_state():
    if platform.system() == "Darwin":
        total = query("/usr/sbin/sysctl", "-n", "hw.memsize").strip()
        pressure = query("/usr/bin/memory_pressure", "-Q")
        match = re.search(r"free percentage:\s*(\d+)%", pressure)
        percent = int(match[1]) if match else None
        total_bytes = int(total) if total.isdigit() else None
        return {
            "total_bytes": total_bytes, "system_wide_free_pct": percent,
            "swap": query("/usr/sbin/sysctl", "-n", "vm.swapusage").strip() or None,
            "vm_stat": query("/usr/bin/vm_stat").strip() or None,
        }
    try:
        memory = Path("/proc/meminfo").read_text(encoding="ascii")
    except OSError:
        memory = ""
    fields = {name: int(value) * 1024 for name, value in re.findall(
        r"^(MemTotal|MemAvailable|SwapFree):\s+(\d+)", memory, re.MULTILINE)}
    return {"total_bytes": fields.get("MemTotal"), "available_bytes": fields.get("MemAvailable"),
            "swap_free_bytes": fields.get("SwapFree")}


def low_memory(state):
    if state.get("system_wide_free_pct") is not None:
        return state["system_wide_free_pct"] < 5
    available = state.get("available_bytes")
    return available is not None and available < MIN_HEADROOM


def smoke(binary, reference, env):
    words = json.loads(reference.read_text(encoding="utf-8"))
    # Two bounded chunks, split between words near the midpoint of the public clip.
    midpoint = (words[0]["start_ms"] + words[-1]["end_ms"]) / 2
    chunks = [[word for word in words if (word["start_ms"] < midpoint) == first] for first in (True, False)]
    rows = []
    for chunk in filter(None, chunks):
        before = memory_state()
        peak_group_rss = 0

        def guard(pgid):
            nonlocal peak_group_rss
            rss = sum(int(size) * 1024 for group, size in re.findall(
                r"^\s*(\d+)\s+(\d+)\s*$", query("/bin/ps", "-ax", "-o", "pgid=", "-o", "rss="), re.MULTILINE)
                if int(group) == pgid)
            peak_group_rss = max(peak_group_rss, rss)
            if rss > MAX_GROUP_RSS:
                return "进程组 RSS 超过 1 GiB"
            if low_memory(memory_state()):
                return "系统可用内存低于保护阈值"
            return None

        with tempfile.TemporaryDirectory(dir=env["TMPDIR"], prefix="segment-") as directory:
            try:
                if low_memory(before):
                    raise StageError("纪要冒烟：开始前系统可用内存低于保护阈值")
                turns = [{"text": word["word"], "start_ms": word["start_ms"], "end_ms": word["end_ms"]}
                         for word in chunk]
                output = command([str(binary)], "纪要冒烟", timeout=SEGMENT_TIMEOUT,
                                 env={**env, "TMPDIR": directory}, capture=True,
                                 stdin=json.dumps(turns).encode(), guard=guard)
                try:
                    row = json.loads(output.stdout)
                    if row["status"] not in {"ok", "warning", "failed"}:
                        raise ValueError("invalid status")
                except (ValueError, KeyError, TypeError) as error:
                    raise StageError("纪要冒烟：输出指标格式无效", output) from error
                if row["status"] == "failed":
                    row["stderr_tail"] = output.stderr_tail
            except StageError as error:
                row = error.failure()
                # On forced termination the Rust tempdir still contains Codex's combined log.
                logs = list(Path(directory).glob(".tmp*/codex.log"))
                if logs:
                    with logs[0].open("rb") as log:
                        row["codex_log_tail"] = tail(log)
        row.update(start_ms=chunk[0]["start_ms"], end_ms=chunk[-1]["end_ms"],
                   sampled_peak_group_rss_bytes=peak_group_rss, memory_before=before, memory_after=memory_state())
        rows.append(row)
        if row["status"] == "failed":
            break

    return {
        "status": "failed" if any(row["status"] == "failed" for row in rows)
        else "warning" if any(row["status"] == "warning" for row in rows) else "ok",
        "transcript_source": "public_librispeech_reference", "segments": rows,
    }

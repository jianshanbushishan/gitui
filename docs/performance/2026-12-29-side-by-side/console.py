"""Measure GitUI's side-by-side Status view in a hidden native Windows console.

Run against the generated fixture only. Each invocation starts one GitUI process.
The clock stops on the first matching console buffer read, confirmed after 5 ms
of unchanged diff cells. These are visible text timings, not GPU presentation or
completion of background syntax highlighting. Columns and rows are zero-based.
"""
import argparse
import csv
import ctypes as ct
from ctypes import wintypes as win
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import traceback
import zlib

K = ct.WinDLL("kernel32", use_last_error=True)
W, H = 220, 40
DIFF, NEW = 66, 142  # 30% left pane, diff body split at column 142
FILES = ("00-unicode.txt", "01-rust.rs", "02-short.txt")
KEYS = {
    "Down": (0x28, "\0"), "Up": (0x26, "\0"), "Right": (0x27, "\0"),
    "Left": (0x25, "\0"), "Esc": (0x1B, "\x1b"), "0": (0x30, "0"),
    "$": (0x34, "$"),  # GitUI's Char('$') binding expects no modifiers
}


class Coord(ct.Structure):
    _fields_ = [("x", win.SHORT), ("y", win.SHORT)]


class Rect(ct.Structure):
    _fields_ = [(x, win.SHORT) for x in ("left", "top", "right", "bottom")]


class KeyInput(ct.Structure):
    # INPUT_RECORD with EventType = KEY_EVENT, then its KEY_EVENT_RECORD.
    _fields_ = [("kind", win.WORD), ("down", win.BOOL), ("repeat", win.WORD),
                ("key", win.WORD), ("scan", win.WORD), ("char", win.WCHAR),
                ("state", win.DWORD)]


def check(result):
    if not result:
        raise ct.WinError(ct.get_last_error())


def handle(name):
    K.CreateFileW.restype = win.HANDLE
    val = K.CreateFileW(name, 0xC0000000, 3, None, 3, 0, None)
    if val == win.HANDLE(-1).value:
        raise ct.WinError(ct.get_last_error())
    return win.HANDLE(val)


class Console:
    def __init__(self):
        self.inp, self.out = handle("CONIN$"), handle("CONOUT$")
        check(K.SetConsoleOutputCP(65001))
        check(K.SetConsoleCP(65001))
        # Shrink the viewport before reducing the backing buffer.
        check(K.SetConsoleWindowInfo(self.out, True, ct.byref(Rect(0, 0, 39, 19))))
        check(K.SetConsoleScreenBufferSize(self.out, Coord(W, H)))
        check(K.SetConsoleWindowInfo(self.out, True, ct.byref(Rect(0, 0, W-1, H-1))))
        check(K.FlushConsoleInputBuffer(self.inp))
        self.cells = ct.create_string_buffer(W * H * 4)  # CHAR_INFO: WCHAR + WORD

    def press(self, name):
        vk, ch = KEYS[name]
        scan = ct.windll.user32.MapVirtualKeyW(vk, 0)
        pair = (KeyInput * 2)(*(KeyInput(1, d, 1, vk, scan, ch, 0) for d in (1, 0)))
        n = win.DWORD()
        start = time.perf_counter()
        check(K.WriteConsoleInputW(self.inp, pair, 2, ct.byref(n)))
        if n.value != 2:
            raise RuntimeError("incomplete key event pair")
        return start

    def read(self):
        rect = Rect(0, 0, W-1, H-1)
        check(K.ReadConsoleOutputW(self.out, self.cells, Coord(W, H),
                                   Coord(), ct.byref(rect)))
        stamp = time.perf_counter()
        if (rect.right, rect.bottom) != (W-1, H-1):
            raise RuntimeError("unexpected console dimensions")
        raw = self.cells.raw
        data = bytearray(W * H * 2)
        data[::2], data[1::2] = raw[::4], raw[1::4]
        # Decode per row so surrogate pairs never shift subsequent rows.
        lines = [data[i:i+2*W].decode("utf-16-le", errors="replace")
                 for i in range(0, len(data), W*2)]
        return stamp, lines, raw


def actions(options):
    yield 0, "startup_unicode", "", 0, False, "start"
    for cycle in range(1, options.cycles+1):
        yield cycle, "focus_diff", "Right", 0, True, "start"
        yield cycle, "line_end", "$", 0, True, "end"
        for _ in range(options.arrows):
            yield cycle, "scroll_left", "Left", 0, True, "left"
            yield cycle, "scroll_right", "Right", 0, True, "end"
        yield cycle, "line_start", "0", 0, True, "start"
        yield cycle, "focus_status", "Esc", 0, False, "start"
        yield cycle, "unicode_to_rust", "Down", 1, False, "start"
        yield cycle, "rust_to_short", "Down", 2, False, "start"
        yield cycle, "short_to_rust", "Up", 1, False, "start"
        yield cycle, "rust_to_unicode", "Up", 0, False, "start"


def expected(file, position):
    if file == 1:
        return ["// Rust fixture"] + [
            f"pub fn sample_{i:04}(x: usize) -> usize {{ x.wrapping_add({i}) }}"
            for i in range(1, 34)]
    if file == 2:
        return [f"S{i:03}-short" for i in range(1, 35)]
    if position == "start":
        return [f"U{i:03}-BEGIN|000abcdefg010abcdefg" for i in range(1, 35)]
    return [f"abcdef0123456789-U{i:03}-END" for i in range(1, 35)]


def match(lines, file, focus, position, markers):
    title = lines[2][DIFF:]
    if (FILES[file] not in title or "(side-by-side)" not in title
            or ("● Diff" in title) != focus
            or ("● Unstaged Changes" in lines[2][:DIFF]) == focus):
        return None
    if focus:
        thumb = DIFF+1 if position == "start" else W-2
        if lines[38][thumb] != "█":
            return None
    elif "█" in lines[38][DIFF:]:
        return None
    # Each of 34 visible body rows must have its own marker at the same
    # column. At the line end, a Left key moves the ASCII suffix one cell right.
    col = lines[4].find(markers[0], NEW)
    if col < 0 or (position != "start" and col != 192 + (position == "left")):
        return None
    if not all(lines[4+i].startswith(m, col) for i, m in enumerate(markers)):
        return None
    return col


def wait_for_screen(con, proc, start, timeout, action, file, focus, position):
    markers = expected(file, position)
    last = None
    polls = 0
    while time.perf_counter() - start < timeout:
        stamp, lines, raw = con.read()
        polls += 1
        if proc.poll() is not None:
            raise RuntimeError(f"GitUI exited ({proc.returncode}) during {action}")
        col = match(lines, file, focus, position, markers)
        if col is None:
            last = None
        else:
            # Include attributes and scrollbar. Exclude the header spinner,
            # command bar and the independently refreshed left pane.
            region = b"".join(raw[4*(y*W+DIFF):4*((y+1)*W)] for y in range(2, 39))
            if region != last:
                last, first, count = region, stamp, polls
            elif stamp - first >= 0.005:
                attr = int.from_bytes(region[6:8], "little")
                return (f"{(first-start)*1000:.3f}", count, col,
                        f"{attr:04x}", f"{zlib.crc32(region):08x}")
        time.sleep(0.0005)
    raise TimeoutError(f"{action} after {timeout}s\n" + "\n".join(lines))


def worker(options, home):
    # dirs::config_dir uses a Windows Known Folder. APPDATA alone is insufficient.
    path = ct.create_unicode_buffer(260)
    if (ct.windll.shell32.SHGetFolderPathW(None, 26, None, 0, path) != 0
            or Path(path.value).resolve() != (home / "AppData/Roaming").resolve()):
        raise RuntimeError("Windows did not isolate RoamingAppData")
    config = Path(path.value) / "gitui"
    config.mkdir()
    (config / "config.ron").write_text(
        "(diff_mode: SideBySide, status_left_ratio: Some(30), ui_language: Some(En))",
        encoding="utf-8")
    con = Console()
    with options.csv.open("w", newline="", encoding="utf-8") as f:
        out = csv.writer(f)
        out.writerow(("label", "cycle", "action", "key", "ms", "polls", "marker_col",
                      "title_attr", "diff_crc32"))
        start = time.perf_counter()
        proc = subprocess.Popen([options.exe], cwd=options.repo)
        try:
            for cycle, action, key, file, focus, pos in actions(options):
                if key:
                    start = con.press(key)
                result = wait_for_screen(con, proc, start, options.timeout,
                                         action, file, focus, pos)
                out.writerow((options.label, cycle, action, key, *result))
                f.flush()
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=5)


def run(options):
    options.csv.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=options.csv.parent, prefix="console-") as tmp:
        home = Path(tmp).resolve()
        roaming, local = home / "AppData/Roaming", home / "AppData/Local"
        roaming.mkdir(parents=True)
        local.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(HOME=str(home), USERPROFILE=str(home), HOMEDRIVE=home.drive,
                   HOMEPATH=str(home)[2:], APPDATA=str(roaming), LOCALAPPDATA=str(local),
                   XDG_CONFIG_HOME=str(home), GIT_CONFIG_GLOBAL="NUL", GIT_CONFIG_SYSTEM="NUL",
                   GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0")
        si = subprocess.STARTUPINFO()
        si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        si.wShowWindow = subprocess.SW_HIDE
        result = subprocess.run([sys.executable, *sys.argv, "--worker", home],
                                env=env, startupinfo=si,
                                creationflags=subprocess.CREATE_NEW_CONSOLE)
        if result.returncode:
            report = home / "error.log"
            if report.exists():
                print(report.read_text(encoding="utf-8"), file=sys.stderr)
            raise SystemExit(result.returncode)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--repo", required=True, type=Path)
    parser.add_argument("--csv", required=True, type=Path)
    parser.add_argument("--label", required=True)
    parser.add_argument("--cycles", type=int, default=3)
    parser.add_argument("--arrows", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--worker", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.exe = args.exe.resolve(strict=True)
    args.repo = args.repo.resolve(strict=True)
    if not all((args.repo / name).is_file() for name in FILES):
        parser.error("expected the generated side-by-side benchmark fixture")
    if args.cycles < 1 or args.arrows < 1 or args.timeout <= 0:
        parser.error("cycles, arrows and timeout must be positive")
    if args.worker:
        try:
            worker(args, args.worker)
        except BaseException:
            (args.worker / "error.log").write_text(traceback.format_exc(), encoding="utf-8")
            sys.exit(1)
    else:
        run(args)

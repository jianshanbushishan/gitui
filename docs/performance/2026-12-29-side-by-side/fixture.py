"""Create a new, fully checked-out Git repository for the Status diff tests."""

import os
from pathlib import Path
import shutil
import subprocess


REPO = Path(__file__).resolve().parents[3] / "target/sbs-implementation/large-repo"
UNICODE, RUST, SHORT = "00-unicode.txt", "01-rust.rs", "02-short.txt"
ROWS = range(1, 81)
RULER = "".join(f"{n:03}abcdefg" for n in range(0, 160, 10))
LONG = "中文👩‍💻a\u0301日本語" * 4096


def git(*args, data=None):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_ATTR_NOSYSTEM="1")
    return subprocess.check_output(["git", *args], cwd=REPO, env=env, input=data)


def history():
    # Import 100 paths per commit in a single process. Each batch gets a new
    # directory so Git can reuse the previous batches' tree objects.
    old = {
        UNICODE: "".join(f"OLD-U{i:03}\n" for i in ROWS),
        RUST: "// Rust fixture\n",
        SHORT: "".join(f"OLD-S{i:03}\n" for i in ROWS),
    }
    for batch in range(1000):
        yield "commit refs/heads/main\n"
        yield f"committer Fixture <fixture@example.invalid> {1700000000 + batch} +0000\n"
        title = f"Add batch {batch:04}\n"
        yield f"data {len(title)}\n{title}"
        for index in range(100):
            if batch == 0 and index < len(old):
                name = list(old)[index]
                content = old[name]
            else:
                name = f"data/{batch:04}/{index:02}.txt"
                content = f"Record {batch:04}-{index:02}\n"
            yield f"M 100644 inline {name}\ndata {len(content)}\n{content}"
        yield "\n"
    yield "done\n"


def main():
    REPO.parent.mkdir(parents=True, exist_ok=True)
    if shutil.disk_usage(REPO.parent).free < 1024**3:
        raise SystemExit("Allow 1 GiB free space for the checkout.")
    REPO.mkdir()  # Refuse to reuse or overwrite any existing directory.
    git("init", "--template=", "--initial-branch=main")
    git("config", "core.autocrlf", "false")
    git("fast-import", "--quiet", "--done", data="".join(history()).encode("ascii"))
    git("-c", "checkout.workers=8", "read-tree", "-mu", "HEAD")

    (REPO / UNICODE).write_bytes("".join(
        f"U{i:03}-BEGIN|{RULER}|{LONG}|abcdef0123456789-U{i:03}-END\n" for i in ROWS
    ).encode())
    (REPO / RUST).write_bytes(("// Rust fixture\n" + "".join(
        f"pub fn sample_{i:04}(x: usize) -> usize {{ x.wrapping_add({i}) }}\n"
        for i in range(1, 3801)
    )).encode())
    (REPO / SHORT).write_bytes("".join(f"S{i:03}-short\n" for i in ROWS).encode())

    tracked = git("ls-files", "-z").count(b"\0")
    commits = int(git("rev-list", "--count", "HEAD"))
    changes = git("status", "--porcelain").decode().splitlines()
    if (tracked, commits) != (100000, 1000) or changes != [
        f" M {name}" for name in (UNICODE, RUST, SHORT)
    ]:
        raise RuntimeError((tracked, commits, changes[:10]))
    print(REPO, tracked, "tracked files,", commits, "commits")
    print(git("diff", "--numstat").decode(), end="")


if __name__ == "__main__":
    main()

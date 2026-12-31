"""Breaks the code on purpose in copies of the tree and shows which tests notice it.

The argument is a Python literal: {"build": command, "breakages": [(name, file, old text,
new text, test command), ...]}. A breakage that no test notices makes the result a failure.
"""

import ast
import os
import queue
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

COPIES = 6
TIMEOUT_S = 240
ROOT = Path("target/checks").resolve()


def shell(command, copy):
    env = os.environ | {"CARGO_TARGET_DIR": str(ROOT / f"t-{copy.name}")}
    try:
        done = subprocess.run(command, shell=True, cwd=copy, env=env, timeout=TIMEOUT_S,
                              capture_output=True, text=True, errors="replace")
    except subprocess.TimeoutExpired:
        return None
    return done.returncode, done.stdout + done.stderr


def judge(result):
    """Tells whether the tests have noticed the breakage and which of them."""
    if result is None:
        return True, "the tests hang"
    code, text = result
    failed = re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)
    if failed:
        return True, ", ".join(sorted({name.split("::")[-1] for name in failed}))
    if code == 0:
        return False, "NOT NOTICED"
    errors = re.findall(r"^error.*", text, re.M) or text.splitlines()[-1:]
    return False, "DOES NOT BUILD: " + "; ".join(errors[:2])


def main():
    task = ast.literal_eval(sys.argv[1])
    wrong = [one[0] for one in task["breakages"] if Path(one[1]).read_text().count(one[2]) != 1]
    if wrong:
        sys.exit(f"the old text is not there exactly once: {wrong}")

    copies = queue.Queue()

    def prepare(number):
        copy = ROOT / f"broken-{number}"
        copy.mkdir(parents=True, exist_ok=True)
        subprocess.run(["rsync", "-rlpc", "--delete", "--exclude=/target", "--exclude=/var",
                        "--exclude=/.git", "--exclude=/.claude", "./", f"{copy}/"], check=True)
        built = shell(task["build"], copy)
        if built is None or built[0] != 0:
            raise SystemExit(f"the untouched copy does not build: {built and built[1][-2000:]}")
        copies.put(copy)

    def approve(command):
        copy = copies.get()
        result = shell(command, copy)
        copies.put(copy)
        if result is None or result[0] != 0:
            raise SystemExit(f"the untouched copy does not pass: {command}")

    def check(one):
        name, file, old, new, command = one
        copy = copies.get()
        path = copy / file
        text = path.read_text()
        try:
            path.write_text(text.replace(old, new))
            noticed, how = judge(shell(command, copy))
        finally:
            path.write_text(text)
            copies.put(copy)
        print(f"{name} | {how}", flush=True)
        return noticed

    count = min(COPIES, len(task["breakages"]))
    with ThreadPoolExecutor(count) as pool:
        list(pool.map(prepare, range(count)))
        # A test that always fails would seem to notice everything.
        list(pool.map(approve, sorted({one[4] for one in task["breakages"]})))
        noticed = list(pool.map(check, task["breakages"]))
    print(f"noticed {sum(noticed)} of {len(noticed)}")
    sys.exit(not all(noticed))


main()

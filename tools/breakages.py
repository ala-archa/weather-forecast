"""Breaks the code on purpose in copies of the tree and shows which tests notice it.

The argument is a Python literal: {"build": command, "breakages": [(name, file, old text,
new text, test command), ...]}. A breakage that no test notices makes the result a failure.
"""

import ast
import os
import queue
import re
import signal
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

COPIES = 6
TIMEOUT_S = 600
# An untouched copy may have to be built from nothing.
BUILD_TIMEOUT_S = 3600
ROOT = Path("target/checks").resolve()


def shell(command, copy, timeout_s=TIMEOUT_S):
    env = os.environ | {"CARGO_TARGET_DIR": str(ROOT / f"t-{copy.name}")}
    # Its own session, otherwise the tests would outlive their shell and disturb the others.
    with subprocess.Popen(command, shell=True, cwd=copy, env=env, start_new_session=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                          errors="replace") as started:
        try:
            text, _ = started.communicate(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            os.killpg(started.pid, signal.SIGKILL)
            return None, started.communicate()[0]
        return started.returncode, text


def judge(result):
    """Tells whether the tests have noticed the breakage and which of them."""
    code, text = result
    failed = re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)
    # The same of unittest in Python. Its ERROR may only mean that nothing could be run.
    failed += re.findall(r"^FAIL: (test_\w+) \(", text, re.M)
    # Node names a test and why it has failed, in one of two forms by its version. A file
    # that cannot be run has no assertion.
    failed += re.findall(r"^✖ (.+) \([\d.]+ms\)\n\s+AssertionError", text, re.M)
    failed += re.findall(
        r"^not ok \d+ - (.+)\n(?:(?!\s*\.\.\.$).*\n)*?\s+code: 'ERR_ASSERTION'", text, re.M)
    if failed:
        return True, ", ".join(sorted({name.split("::")[-1] for name in failed}))
    if code is None:
        # A busy machine does the same, so it proves nothing.
        return False, "RAN OUT OF TIME"
    if code == 0:
        return False, "NOT NOTICED"
    errors = re.findall(r"^(?:error|ERROR: |\w*Error: ).*", text, re.M) or text.splitlines()[-1:]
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
        trimmed = shell("sh tools/trim-build.sh", copy)
        if trimmed[0] != 0:
            raise SystemExit(f"the old builds are not removed: {trimmed[1][-2000:]}")
        built = shell(task["build"], copy, BUILD_TIMEOUT_S)
        if built[0] != 0:
            raise SystemExit(f"the untouched copy does not build: {built[1][-2000:]}")
        copies.put(copy)

    def approve(command):
        copy = copies.get()
        result = shell(command, copy, BUILD_TIMEOUT_S)
        copies.put(copy)
        if result[0] != 0:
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

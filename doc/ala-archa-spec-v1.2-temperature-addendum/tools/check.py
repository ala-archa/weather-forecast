#!/usr/bin/env python3
"""Минимальная проверка дополнения и интеграции со списком этапов 1.0."""
import csv
import itertools
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

def check(ok, msg):
    if not ok:
        raise SystemExit(f"Ошибка — {msg}")

def rows(name):
    with (ROOT/"reference"/name).open(encoding="utf-8", newline="") as source:
        yield from csv.DictReader(source)

def plan_test():
    with tempfile.TemporaryDirectory() as tmp:
        plan = Path(tmp)/"PLAN.md"
        steps = Path(tmp)/"STEPS.md"
        todo = (ROOT/"STEPS.md").read_text(encoding="utf-8").replace("[x]","[ ]").replace("[X]","[ ]")
        def run_plan(n, extra=todo, bad=False):
            p = "".join(f"- [{'x' if i<=n else ' '}] **{i:02}** test\n" for i in range(1,68))
            plan.write_text(p, encoding="utf-8")
            steps.write_text(extra, encoding="utf-8")
            cmd = [sys.executable, str(ROOT/"tools"/"status.py"), str(plan), "--steps", str(steps)]
            result = subprocess.run(cmd, capture_output=True, encoding="utf-8")
            check(result.returncode == (2 if bad else 0), f"status.py({n}) {result.stderr}")
            check(plan.read_text(encoding="utf-8")==p and steps.read_text(encoding="utf-8")==extra, "изменён план")
            return result.stdout
        check("  04a " not in run_plan(0), "пустой план")
        check("  04a " in run_plan(12), "шаг 12")
        partial = todo.replace("[ ] **04a**", "[x] **04a**")
        s = run_plan(50, partial)
        check(all(f"  {k} " in s for k in ("22a","24a","31a")) and "  46a " not in s, "шаг 50")
        check("39/39" in run_plan(67, todo.replace("[ ]", "[X]")), "закрытый список")
        run_plan(67,todo.replace("**67a**","**66a**"),bad=True)
        run_plan(67,todo.replace("после `03`","после `03a`"),bad=True)
        run_plan(67,todo.replace("после `03`","после `99`"),bad=True)
        run_plan(67,todo.replace("после `03`","после `05`"),bad=True)

def main():
    for name in ["README.md","STEPS.md","SOURCES.md","REVIEW.md","DATA.md","TEMPERATURE.md","ACCEPTANCE.md",
                 "reference/README.md","rust-reference/README.md"]:
        path=ROOT/name
        for link in re.findall(r"\]\(([^)]+)\)", path.read_text(encoding="utf-8")):
            if not link.startswith(("https://","http://","#")):
                check((path.parent/link.split("#")[0]).is_file(),f"{name} → {link}")
    plan_test()
    ac = (ROOT/"ACCEPTANCE.md").read_text(encoding="utf-8")
    check(re.findall(r"^\| (T\d\d)", ac, re.M)==[f"T{i:02}" for i in range(1,19)],"ID сценариев")
    keys = list(rows("expected.csv"))
    expected = set(itertools.product("123",["Trio","TrioAI","AIFS"],["static","hour30d","month"]))
    check(len(keys)==27 and {(r["D"],r["mix"],r["mode"]) for r in keys}==expected,"набор контролей")
    check(sum(bool(r["cold_hours"]) for r in keys)==18,"счётчики холода")
    check([r["model"] for r in rows("grid.csv")]==["GFS","ICON","IFS25","IFS9","AIFS"],"порядок узлов")
    obs = {}
    n = [0,0,0]
    for i, r in enumerate(rows("days.csv")):
        d = int(r["D"])
        t = int(r["utc_hour"])
        check(i//17472+1==d and t==482136+i%17472, f"неверный час {i}")
        check(obs.setdefault(t,r["obs_c"])==r["obs_c"], "наблюдения по D различаются")
        n[d-1]+=int(t>=490896 and all(r.values()))
    check(i+1==52416 and len(obs)==17472 and sum(map(bool,obs.values()))==11808,"охват")
    check(n==[6086,6125,6086],"маска данных")
    subprocess.run([sys.executable,str(ROOT/"tools"/"evidence.py")],check=True)
    print("OK · 39 пунктов, 18 сценариев, ссылки, статусы, входные данные и 27 контрольных строк")

if __name__=="__main__":
    main()

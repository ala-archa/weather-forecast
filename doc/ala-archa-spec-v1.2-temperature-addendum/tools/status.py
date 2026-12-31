#!/usr/bin/env python3
"""Показать дополнение относительно фактического PLAN.md, ничего не менять."""
import argparse
from graphlib import TopologicalSorter, CycleError
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
BASE = re.compile(r"^- \[([ xX])\] \*\*(\d{2})\*\*\s")
EXTRA = re.compile(r"^- \[([ xX])\] \*\*(\d{2}[a-z])\*\* (P[012]|SAT) · после `([^\x60]*)` · (.+)")
IDS = "03a 04a 06a 22a 23a 24a 31a 34a 35a 36a 37a 38a 41a 42a 43a 43b 46a 46b 48a 52a 54a 55a 55b 55c 56a 56b 56c 57a 57b 58a 59a 60a 61a 62a 63a 64a 65a 66a 67a".split()

def load(path, rx, ids):
    items = {}
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        m = rx.match(line)
        if not m:
            continue
        mark, key, *rest = m.groups()
        if key in items:
            raise ValueError(f"{path.name} — повтор ID {key}")
        items[key] = (mark.lower() == "x", *rest)
    if set(items) != set(ids):
        raise ValueError(f"{path.name} — проверить номера и формат строк {sorted(set(items)^set(ids))}")
    return items

def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("plan", type=Path, help="Рабочая копия PLAN.md версии 1.0")
    ap.add_argument("--steps", type=Path, default=ROOT/"STEPS.md", help="Копия STEPS.md с отметками")
    ap.add_argument("--all", action="store_true", help="Показать и недостающие входы")
    args = ap.parse_args()
    base = load(args.plan, BASE, [f"{i:02d}" for i in range(1,68)])
    ext = load(args.steps, EXTRA, IDS)
    spec = load(ROOT/"STEPS.md", EXTRA, IDS)
    if any(v[1:3] != spec[k][1:3] for k,v in ext.items()):
        raise ValueError("Требуется список с зависимостями 1.2. Для 1.1 используйте перенос.")
    known = {**base, **ext}
    deps = {k: set(v[2].split(",")) for k,v in ext.items()}
    for key, ds in deps.items():
        if not ds or ds - set(known):
            raise ValueError(f"Проверьте зависимости {key} {ds-set(known)}")
    tuple(TopologicalSorter(deps).static_order())
    done = {k for k,v in known.items() if v[0]}
    print(f"По отметкам выполнено {len(done & set(base))}/67 основных и {len(done & set(ext))}/{len(ext)} дополнительных задач.")
    for priority in ("P0","P1","P2","SAT"):
        subset = [k for k,v in ext.items() if v[1] == priority and k not in done]
        ready = [k for k in subset if deps[k] <= done]
        print(f"\n{priority} · доступны {len(ready)} из {len(subset)} оставшихся")
        for k in ready:
            print(f"  {k}  {ext[k][3].split(' Провер')[0]}")
        if args.all:
            for k in subset:
                if k not in ready:
                    print(f"  {k}  ждёт {', '.join(sorted(deps[k]-done))}")
    for k in ext:
        if k in done and not deps[k] <= done:
            print(f"Сверьте отметку {k} — не отмечены {', '.join(sorted(deps[k]-done))}")
    print("\nУчитываются прямые зависимости T1. Рабочий код и содержимое PR не проверялись.")

if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, CycleError) as exc:
        print(f"Ошибка разбора — {exc}", file=sys.stderr)
        sys.exit(2)

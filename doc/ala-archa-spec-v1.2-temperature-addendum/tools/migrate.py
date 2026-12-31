#!/usr/bin/env python3
"""Копировать отметки и концевые пометки из STEPS.md редакции 1.1 в новый файл 1.2."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

ROOT=Path(__file__).resolve().parents[1]
RX=re.compile(r"^- \[([ xX])\] \*\*(\d\d[a-z])\*\*")

def migrate(old,out):
    ids=json.loads((ROOT/"tools/old-prefixes.json").read_text(encoding="utf-8"))
    prev={}
    manual=[]
    for line in old.read_text(encoding="utf-8-sig").splitlines():
        m=RX.match(line)
        if not m:
            continue
        mark,key=m.groups()
        if key in prev or key not in ids:
            raise ValueError(f"Ожидался исходный список 1.1 с уникальными ID. Проверьте {key}")
        n,expected=ids[key]
        norm=line[:3]+" "+line[4:n]
        if hashlib.sha256(norm.encode()).hexdigest()==expected:
            note=line[n:]
        else:
            note=""
            manual.append((key,line))
        prev[key]=mark,note
    if set(ids)!=set(prev):
        raise ValueError(f"Не найдены строки 1.1 {sorted(set(ids)-set(prev))}")
    result=[]
    seen=set()
    for line in (ROOT/"STEPS.md").read_text(encoding="utf-8").splitlines():
        m=RX.match(line)
        if m:
            key=m[2]
            if key in seen:
                raise ValueError(f"ID {key} повторяется в 1.2")
            seen.add(key)
            mark,note=prev.get(key,(" ",""))
            line=line[:3]+mark+line[4:]+note
        result.append(line)
    if seen!=set(prev)|{"58a","59a","60a"}:
        raise ValueError("Повреждён шаблон 1.2")
    if manual:
        result.extend(["","## Изменённые строки из 1.1 для ручной сверки",""])
        result.extend("> "+line+"\n" for _,line in manual)
    with out.open("x",encoding="utf-8") as f:
        f.write("\n".join(result)+"\n")
    print(f"Готово · 36 прежних ID и 3 новых. Перенесено отметок {sum(v[0] != ' ' for v in prev.values())}.")
    if manual:
        print("Изменённый текст сохранён отдельным блоком. Сверьте",", ".join(k for k,_ in manual))
    print("Сверьте изменения по REVIEW.md. Произвольные заметки вне строк задач остаются в исходном файле.")

if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old",type=Path)
    parser.add_argument("out",type=Path)
    args=parser.parse_args()
    try:
        migrate(args.old,args.out)
    except (OSError,ValueError) as exc:
        sys.exit(f"Перенос отменён — {exc}")

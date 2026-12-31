#!/usr/bin/env python3
"""Проверить зависимости 1.0, 1.2 и W. Ничего не записывает."""
import argparse, json, re, sys
from pathlib import Path
from graphlib import TopologicalSorter
ROOT=Path(__file__).resolve().parents[1]
TOKEN=re.compile(r'^\s*[-*] \[([ xX])\]\s+\*\*([0-9]{2}[a-z]?|W[0-9]{2})\*\*\s+(.*)$')
EXTRA=re.compile(r'^(P0|P1|P2|UI) · к ([0-9/a-z]+) · после `([^`]+)` · (.+)$')
def require(cond,msg):
    if not cond: raise ValueError(msg)
def graph():
    g=json.loads((ROOT/'tools/graph.json').read_text())
    require(len(g)==140,'ожидается 140 ID')
    for k,v in g.items():
        require(len(set(v['deps']))==len(v['deps']) and set(v['deps'])<=g.keys(),f'входы {k}')
        if v['group']!='w':
            require(not any(p.startswith("W") for p in v['deps']),'обратная зависимость')
        else:
            require(all(st in g and g[st]['group']=='base' for st in v['stage'].split('/')),f'этап {k}')
    tuple(TopologicalSorter({k:v['deps'] for k,v in g.items()}).static_order())
    return g
def read(path,g,groups):
    required={k for k,v in g.items() if v['group'] in groups}
    found={}
    for line in path.read_text(encoding='utf-8-sig').splitlines():
        m=TOKEN.fullmatch(line)
        if not m:continue
        mark,k,title=m.groups()
        if k not in required:
            if 'w' in groups and k.startswith('W'):raise ValueError('неизвестный ID '+k)
            continue
        require(k not in found,f'{path} — повтор {k}')
        v=g[k]
        if v['group']=='w':
            x=EXTRA.fullmatch(title)
            require(x and (x[1],x[2],x[3].split(','))==(v['priority'],v['stage'],v['deps']),f'{k} — изменены этап или зависимости')
            title=x[4]
        elif v['group']=='t1':
            x=re.search(r'после `([^`]*)`',title)
            require(x and x[1].split(',')==v['deps'],f'{k} — проверьте формат и редакцию 1.2')
        found[k]=(mark!=' ',title)
    require(found.keys()==required,f'{path} — не найдены ID {sorted(required-found.keys())}')
    return found
def run(args):
    g=graph()
    old=read(args.plan,g,{'base'})
    old.update(read(args.t12,g,{'t1'}))
    rows=read(args.steps,g,{'w'})
    data={**old,**rows}
    marked={k for k,(done,_) in data.items() if done}
    effective=set()
    for k in TopologicalSorter({k:v['deps'] for k,v in g.items()}).static_order():
        if k in marked and set(g[k]['deps'])<=effective:effective.add(k)
    for name,label in [('base','1.0'),('t1','1.2'),('w','1.3.1')]:
        ids={k for k in g if g[k]['group']==name}
        print(f'{label} отмечено {len(ids & marked)}/{len(ids)}')
    for k in sorted(marked-effective):
        dep=', '.join(p for p in g[k]['deps'] if p not in effective)
        print(f'Сверить {k} — не подтверждены {dep}')
    for priority in ['P0','UI','P1','P2']:
        print('\n'+priority)
        for k,(_,title) in rows.items():
            if k in marked or g[k]['priority']!=priority:continue
            need=[p for p in g[k]['deps'] if p not in effective]
            if not need:print(k,'можно начать —',title)
            elif args.all:print(k,'ждёт',', '.join(need))
    print('\nВходы взяты из зафиксированного графа. Отметки не подтверждают работу кода.')
    return 1 if marked!=effective else 0
if __name__=='__main__':
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('plan',type=Path,help='PLAN.md редакции 1.0')
    ap.add_argument('t12',type=Path,help='рабочий список 1.2')
    ap.add_argument('--steps',type=Path,default=ROOT/'STEPS.md')
    ap.add_argument('--all',action='store_true',help='показать также недостающие входы')
    try:sys.exit(run(ap.parse_args()))
    except (KeyError,ValueError,OSError) as e:sys.exit('Ошибка чтения плана — '+str(e))

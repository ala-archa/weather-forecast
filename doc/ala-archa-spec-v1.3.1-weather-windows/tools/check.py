#!/usr/bin/env python3
"""Static checks of the addendum only. Python 3.10+, no dependencies."""
from pathlib import Path
from datetime import date,timedelta
from collections import Counter
import re,io,csv,json,hashlib,zipfile,sys
sys.dont_write_bytecode=True
from status import ROOT,graph,read,require
p=ROOT
g=graph()
require(hashlib.sha256((p/'tools/graph.json').read_bytes()).hexdigest() ==
        'a500bdb0d8484bcccf87d2e82aaf21a5d94deb89ee6cae4264b14d830b75bded',
        'unexpected change in the 1.3 task graph')
for versioned in ['kernel/Cargo.toml', 'kernel/Cargo.lock']:
    require('version = "1.3.1"' in (p/versioned).read_text().splitlines(), versioned)
steps=read(p/'STEPS.md',g,{'w'})
require(Counter(g[k]['priority'] for k in steps)=={'P0':5,'UI':4,'P1':18,'P2':7},'priority')
for k in steps:
    require(all(x<k for x in g[k]['deps'] if x.startswith('W')),k)
test_ids=re.findall(r'^\*\*(J[0-9]{2})\.',(p/'TESTS.md').read_text(),re.M)
require(len(test_ids)==29,'duplicate or missing J ID')
checks=set(test_ids)
require(checks=={f'J{i:02d}' for i in range(1,30)},'test ids')
used=set()
for k in steps:
    ids=set(re.findall(r'J\d\d',steps[k][1]))
    require(ids and ids<=checks,k)
    used.update(ids)
require(used==checks,'unused tests')
for f in list(p.glob('*.md'))+[p/'reference/README.md']:
    body=f.read_text()
    require(body.count('```')%2==0,f.name)
    for link in re.findall(r'\[[^\]]*\]\(([^)\s]+)\)',body):
        if link.startswith('https://'): continue
        t=(f.parent/link.split('#')[0]).resolve()
        require(t.is_relative_to(p) and t.exists(),f'{f.name} {link}')
def data(k):
    with open(p/'reference'/(k+'.csv'),newline='') as f:
        yield from csv.DictReader(f)
def idate(i):return date(2026,8,22)+timedelta(days=i)
count=0
for i,r in enumerate(data('members')):
    n,m=divmod(i,51)
    j,d=divmod(n,3)
    require((r['t'],int(r['d']),int(r['member']))==(str(idate(j)),d+1,m),f'row {i}')
    require(r['init']==str(idate(j)-timedelta(days=d+1)),f'init {i}')
    count+=1
require(count==19890,'members')
require([r['t'] for r in data('obs')]==[str(idate(j)) for j in range(130)],'calendar')
require(len(list(data('probabilities')))==390 and len(list(data('pairs')))==303,'case count')
with zipfile.ZipFile(p/'evidence/ala-archa-joint-weather-2026.zip') as z:
    require(z.testzip() is None,'evidence zip')
    prefix='ala-archa-joint-weather-2026/'
    for row in z.read(prefix+'SHA256SUMS').decode().splitlines():
        digest,f=row.split('  ',1)
        require(hashlib.sha256(z.read(prefix+f)).hexdigest()==digest,f)
    for f in (p/'reference').glob('*.csv'):
        if f.name not in ('members.csv','obs.csv'):
            require(z.read(prefix+'trip/'+f.name)==f.read_bytes(),f.name)
print('OK — 67 + 39 + 34, граф без циклов, 29 групп проверок, ссылки, календарь, данные исследования')

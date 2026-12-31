"""Optional. Re-extract the fixture without a network connection or any model fit."""
from pathlib import Path
from datetime import datetime,timedelta
import csv,gzip,io,json,sys,zipfile
import numpy as np
root=Path(__file__).resolve().parents[1]
target=Path(sys.argv[1])
target.mkdir(exist_ok=False, parents=True)
z=zipfile.ZipFile(root/'evidence/ala-archa-joint-weather-2026.zip')
def get(f):return z.read('ala-archa-joint-weather-2026/trip/'+f)
def obs(f):return csv.DictReader(io.StringIO(gzip.decompress(get(f+'.csv.gz')).decode()))
def key(t):return datetime.fromisoformat(t)
W={key(r['utc']):r['gust'] for r in obs('wind')}
C={key(r['t']):r['temp_c'] for r in obs('stations') if r['site']=='Adygene'}
R={key(r['t']):r for r in obs('synop')}
for f in 'probabilities rain_fit pairs partial identity penalty return uncertain'.split():
    (target/(f+'.csv')).write_bytes(get(f+'.csv'))
store=np.load(io.BytesIO(get('ensemble.npz')), allow_pickle=False)
lookup={k:{str(t):i for i,t in enumerate(store['d'+k])} for k in 'TWP'}
a={k:store[k].astype(float) for k in 'TWP'}
for k in ('ENS','P','T'):
    meta=json.loads(get(k+'.json'))
    assert meta['snapshot']=='6ZN6DQA84TFH86AQZ93G'
    assert meta['members']==list(range(51)) and meta['lead_h']==list(range(3,85,3))
def labels(s,n):return [s+str(i) for i in range(n)]
with (target/'members.csv').open('w',newline='') as f,(target/'obs.csv').open('w',newline='') as o:
    emit=csv.writer(f,lineterminator='\n').writerow
    truth=csv.writer(o,lineterminator='\n').writerow
    emit(['t','init','d','member']+labels('t',5)+labels('w',4)+labels('prate',4))
    truth(['t']+labels('c',5)+labels('gust',12)+labels('r',4))
    for day in range(130):
        t=datetime(2026,8,22)+timedelta(days=day)
        def at(h):return t+timedelta(hours=h)
        truth([t.date()]+[C.get(at(i),'') for i in range(0,13,3)]
              +[W.get(at(i),'') for i in range(1,13)]
              +[R.get(at(i),{}).get('mark' if i%6==0 else 'now_recent','') for i in (3,6,9,12)])
        for d in (1,2,3):
            init=(t-timedelta(days=d)).date()
            for m in range(51):
                line=[t.date(),init,d,m]
                for k in 'TWP':
                    line.extend(map(float,a[k][lookup[k][str(init)],d*8-int(k=='T'):d*8+4,m]))
                emit(line)
z.close()

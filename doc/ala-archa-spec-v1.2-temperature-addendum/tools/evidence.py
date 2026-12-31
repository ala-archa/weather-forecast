#!/usr/bin/env python3
"""Проверка результатов изолированно от сети и логики производственного проекта."""
import csv
from datetime import datetime as dt
from hashlib import sha256
from itertools import groupby
from pathlib import Path
from statistics import median, mean, correlation, quantiles
from urllib.parse import parse_qs,urlparse
import math
import json

REF=Path(__file__).resolve().parents[1]/"reference"
SAT=REF/"satellite"
OBS=REF/"adapters"

def expect(value,msg):
    if not value:
        raise ValueError(msg)

def rows(p):
    with p.open(encoding="utf-8",newline="") as f:
        yield from csv.DictReader(f)

def read(p):
    return json.loads(p.read_text(encoding="utf-8"))

def ifs():
    r=read(OBS/"ifs9.json")
    params=parse_qs(urlparse((OBS/"ifs9.url").read_text().strip()).query)
    run=dt.fromisoformat(params['run'][0])
    h=r["hourly"]
    expect(params["models"]==["ecmwf_ifs"] and params['elevation']==['nan'] and r["utc_offset_seconds"]==0,"IFS9 product")
    expect(all(len(v)==120 for v in h.values()),"IFS9 lengths")
    leads=[(dt.fromisoformat(t)-run).total_seconds()/3600 for t in h["time"]]
    expect(leads==list(range(120)) and all(map(math.isfinite,h["temperature_2m"])),"IFS9 input")
    expect(sum(0<=h<=90 for h in leads)==91,"IFS9 limits")
    print("T07 · IFS9 91/120")

def cold():
    y=[float(a["obs_c"]) if a["obs_c"] else None for a in rows(REF/"days.csv") if a["D"]=="1"]
    def events(values,q):
        mask=[None if v is None else v<=q for v in values]
        groups=[(k,len(list(g))) for k,g in groupby(mask)]
        n=sum(prev is False and cur is True and nxt is False for (prev,_),(cur,_),(nxt,_) in zip(groups,groups[1:],groups[2:]))
        return mask.count(True),n
    expect(events([-9,-10,-11,-9,-12,-9],-10)==(3,2),"T14 sample")
    expect(events([-9,-10,None,-11,-9],-10)==(2,0),"T14 gap")
    for yy,expected in [(y,[(4950,144),(1027,70),(241,25)]),(y[8760:],[(2858,84),(678,47),(201,20)])]:
        results=[events(yy,q) for q in (0,-10,-15)]
        expect(results==expected,"T14 episodes")
    print("T14 · полные эпизоды за весь период 144/70/25, в 2026 году 84/47/20")

def isoc():
    e=list(rows(OBS/"trio_d1_errors.csv"))
    for code,n,r in [("",1278,.179527),("ws",953,.001220),("ws1",325,.398327)]:
        sub=[x for x in e if not code or x["golubin_stream"]==code]
        expect(len(sub)==n and len(set(x['utc'] for x in sub))==n,"T15 count")
        a=correlation([float(x["hut"]) for x in sub],[float(x["golubin"]) for x in sub])
        expect(abs(a-r)<1e-6,"T15 correlation")
    err=[]
    big=list(rows(OBS/"big_hourly.csv"))
    for row in big:
        if not row["interp_c"]:
            continue
        x,y,a,b,t,i=(float(row[k]) for k in ("offset_before_s","offset_after_s","before_c","after_c","temp_c","interp_c"))
        val=a-x*(b-a)/(y-x)
        expect(x<0<y and y-x<=2100 and abs(val-i)<.000006,"T15 bracket")
        err.append(abs(t-val))
    expect(len(big)==2347 and len(err)==2323 and round(median(abs(float(r['offset_s'])) for r in big),1)==828.3,"T15 offsets")
    expect(round(mean(err),2)==.23 and round(quantiles(err,n=10,method="inclusive")[8],2)==.54,"T15 difference")
    print("T15 · Голубина r=0,180 / 0,001 / 0,398. Большая Ала-Арча 2323 пары")

def satellites():
    iodc=list(rows(SAT/"iodc.csv"))
    expect(len(iodc)==3 and len(set(r["collection"] for r in iodc))==3,"S01 count")
    expect(sum(r["date"].split('/')[0]==r["date"].split('/')[1] for r in iodc)==2,"S01 timestamps")
    expect(all(r["date"].split('/')[1]<r["catalog_updated"] for r in iodc),"S01 update")
    v=read(SAT/"viirs-v3r2.json")["files"]
    h=read(SAT/"viirs-parallax.json")
    q=read(SAT/"viirs-snow.json")
    expect(len(v)==5 and v["SnowCover"]["url"]==q["url"] and v["CloudHeight"]["url"]==h["url"],"S02 identity")
    cloud=v["CloudHeight"]["fields"]["CldTopHght"]
    snow=v["SnowCover"]["fields"]["SnowFraction"]
    expect(cloud['shape']==[768,3200] and snow['shape']==[1536,6400],"S02 shape")
    valid=[dict(zip(h["columns"],r)) for r in h["values"] if r[6]!=cloud['_FillValue']]
    expect(len(valid)==9 and len(h["values"])==32 and all(r["CloudHgtQF"]==0 for r in valid),"S02 fill")
    shifts=[math.hypot((r['Latitude_Pc']-r['Latitude'])*111.1,(r['Longitude_Pc']-r['Longitude'])*82.15) for r in valid]
    expect(sorted(round(s*1000) for s in shifts if s>0)==[137,611,997],"S02 parallax")
    expect(sum(q["quality_counts_both_fields"].values())==124 and len(q['values'])==7 and snow['_FillValue']==-128,"S02 snow")
    expect(sorted(r[4] for r in q['values'])==[1,5,7,13,17,24,32],"S02 fractions")
    print("S01/S02 · 3 каталога, 5 продуктов, 9 высот, 7 значений SnowFraction")
    # Независимая проверка пересечения по каждой целевой ячейке.
    def weights(start):
        return [(i,min(start+30,20*i+20)-max(start,20*i)) for i in range(start//20,(start+29)//20+1)]
    xs=[weights(11+30*x) for x in range(167)]
    ys=[weights(15+30*y) for y in range(167)]
    manifests=list(rows(SAT/"s2.csv"))
    expect(len(manifests)==6,"S03 count")
    for f in manifests:
        data=(SAT/(f['scene_id']+'.scl8')).read_bytes()
        expect(len(data)==252*252 and max(data)<=11 and sha256(data).hexdigest()==f['crop_sha256'],"S03 crop")
        area=[0]*12
        none=full=0
        for r,vy in enumerate(ys):
            for c,vx in enumerate(xs):
                cell=[0]*12
                for i,a in vy:
                    for j,b in vx:
                        k=data[252*i+j]
                        cell[k]+=a*b
                        area[k]+=a*b
                D=cell[4]+cell[5]+cell[11]
                expect(sum(cell)==900,"S03 overlap")
                none+=int(D==0)
                full+=int(D==900)
                if (r,c)==(17,25):
                    expect([D,cell[11]]==[int(f[k]) for k in ("station_land_m2","station_scl11_m2")],"S03 hut")
        expect(area==[int(f[f"scl{k}_m2"]) for k in range(12)] and sum(area)==25100100,"S03 area")
        D=area[4]+area[5]+area[11]
        expect([D,none,full]==[int(f[k]) for k in ("land_observed_m2","cells_no_land","cells_fully_observed")],"S03 D")
        print(f"S03 · {f['scene_id']} coverage={D/25100100:.4f}  missing={none}  snow_ice={area[11]/D if D else None}")
    # Синтетические 30-минутные записи. Вызывающий код уже проверил QC.
    def water(items,unit):
        if len(items)!=2 or [x[0] for x in items]!=[0,30] or items[0][1]!=items[1][1]:
            return None
        if unit not in ("mm/h","mm") or any(x[2] is None for x in items):
            return None
        return sum(x[2] for x in items)*(.5 if unit=="mm/h" else 1)
    expect(water([(0,'E',2),(30,'E',6)],'mm/h')==water([(0,'F',1),(30,'F',3)],'mm')==4,"S04 units")
    expect(all(water(a,'mm/h') is None for a in [[(0,'E',2)],[(0,'E',2),(30,'F',6)],[(0,'E',2),(0,'E',6)],[(0,'E',2),(30,'E',None)]]),"S04 missing")
    print("S04 · синтетические интервалы IMERG")

if __name__=="__main__":
    ifs()
    cold()
    isoc()
    satellites()

"""Test harness only. Python 3.10+, curl not used. No network or API access."""
import json, pathlib, subprocess, hashlib, sys, tempfile, math, struct, os, shutil, random
P = pathlib.Path
lab = P(__file__).resolve().parent
n = 167*167
B = 262144
def sha(data):
    return hashlib.sha256(data).hexdigest()
def need(cond):
    if not cond: raise ValueError("invalid object")
def gen(p):
    subprocess.run(['cargo','run','--locked','--offline','--release','--',str(lab.parent/'geo'/'data'),str(p)],cwd=lab,check=True)
def validate(m):
    need(m['kind']=='synthetic' and m['stream']=='demo-compact-v1' and 72<=m['hours']<=84)
    need([v['id'] for v in m['objects']]==['static']+[f'h{i:03}' for i in range(m['hours'])])
    for o in m['objects']:
        need(1<=o['bytes']<=1100000 and o['raw_bytes']==(4*n if o['id']=='static' else 36*n))
def write(path,buf,expected):
    need(sha(buf)==expected)
    if path.exists():
        need(path.read_bytes()==buf)
        return
    temp=path.with_suffix('.writing')
    temp.write_bytes(buf)
    os.replace(temp,path)
def check(folder,o):
    chunks=[folder/f"{o['id']}.{b}" for b in range(math.ceil(o['bytes']/B))]
    need(all(p.exists() for p in chunks))
    raw=b''.join(p.read_bytes() for p in chunks)
    need(len(raw)==o['bytes'] and sha(raw)==o['sha256'])
    # Fixtures are generated locally. This harness must never be used as a network decoder.
    buf=subprocess.run(['zstd','-dq','--stdout'],input=raw,capture_output=True,check=True).stdout
    need(len(buf)==o['raw_bytes'])
    return buf
def reject(fn):
    try:fn()
    except ValueError:return
    raise AssertionError('negative case accepted')
def test(base):
    src=base/'server'
    gen(src)
    m=json.loads((src/'manifest.json').read_bytes())
    validate(m)
    reject(lambda:validate(dict(m,hours=71)))
    reject(lambda:validate(dict(m,objects=m['objects'][:-1])))
    reject(lambda:validate(dict(m,kind='operational')))
    stage=base/'stage'
    stage.mkdir()
    active=base/'active'
    active.write_text('previous')
    objs=m['objects']
    blocks=[]
    for o in objs:
        buf=(src/(o['id']+'.zst')).read_bytes()
        for b in range(math.ceil(len(buf)/B)):
            block=buf[b*B:(b+1)*B]
            blocks.append((stage/f"{o['id']}.{b}",block,sha(block)))
    for a in blocks[:7]:write(*a)
    write(*blocks[0])
    path,blk,digest=blocks[7]
    reject(lambda:write(path,blk[:-1],digest))
    reject(lambda:check(stage,objs[-1]))
    need(active.read_text()=='previous')
    # Discard all volatile client state and rebuild list from disk.
    missing=[a for a in blocks if not a[0].exists()]
    need(len(missing)==len(blocks)-7)
    for a in missing[::-1]:write(*a)
    path.write_bytes(blk[:-1]+bytes([blk[-1]^1]))
    reject(lambda:check(stage,next(o for o in objs if o['id']==path.name.split('.')[0])))
    path.unlink()
    write(path,blk,digest)
    need(active.read_text()=='previous')
    for o in objs:
        buf=check(stage,o)
        i=17*167+25
        if o['id']=='static':
            need(struct.unpack_from('<h',buf,2*i)[0]==3369)
        else:
            q=[struct.unpack_from('<h',buf,2*(j*n+i))[0] for j in range(18)]
            need(q[3]+1>=math.hypot(q[1],q[2]) and q[17]&64)
            need(q[14]<=q[0]<=q[15] and q[6]>=0)
    tmp=base/'pointer.tmp'
    tmp.write_text('demo-compact-v1/1')
    os.replace(tmp,active)
    need(active.read_text()=='demo-compact-v1/1')
    # Exercise four parts on an incompressible frame.
    raw=random.Random(100).randbytes(36*n)
    testbuf=subprocess.run(['zstd','-q','-3','--stdout'],input=raw,capture_output=True,check=True).stdout
    x={'id':'noise','raw_bytes':len(raw),'bytes':len(testbuf),'sha256':sha(testbuf)}
    need(math.ceil(len(testbuf)/B)==4)
    for k in [2,0,2,1,3]:
        block=testbuf[k*B:(k+1)*B]
        write(stage/f'noise.{k}',block,sha(block))
    need(check(stage,x)==raw)
    size=sum(o['bytes'] for o in objs)
    print(f"PASS objects={len(objs)} blocks={len(blocks)} bytes={size} min_seconds_800kbit={size/100000:.2f}")
    print('PASS incomplete / duplicate / corrupted block / restart from staged files / reversed upload / 4-part noise')
if __name__=='__main__':
    with tempfile.TemporaryDirectory() as t:test(P(t))

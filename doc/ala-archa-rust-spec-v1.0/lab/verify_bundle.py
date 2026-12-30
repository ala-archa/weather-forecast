import os,json,re,sys,yaml,zipfile,hashlib,subprocess,collections,struct,ast
from pathlib import Path as P
import jsonschema
from openapi_spec_validator import validate
os.chdir(P(__file__).resolve().parents[1])
class Unique(yaml.SafeLoader):pass
def loadmap(loader,node,deep=False):
 m={}
 for k,v in node.value:
  kk=loader.construct_object(k,deep=deep)
  assert kk not in m,kk
  m[kk]=loader.construct_object(v,deep=deep)
 return m
Unique.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG,loadmap)
def j(p):return json.loads(P(p).read_text())
def y(p):return yaml.load(P(p).read_text(),Loader=Unique)
def h(p):return hashlib.sha256(p.read_bytes()).hexdigest()
for f in P('.').rglob('*.yaml'):y(f)
for f in P('.').rglob('*.json'):
 if 'target' not in f.parts: j(f)
for f in P('.').rglob('*.py'):ast.parse(f.read_text())
for f in P('evidence').glob('*.zip'):
 with zipfile.ZipFile(f) as z:
  assert z.testzip() is None
  assert not any('..' in x.split('/') or x.startswith('/') for x in z.namelist())
for f in P('.').rglob('*.md'):
 for u in re.findall(r'\]\(([^)]*)\)',f.read_text()):
  if not u.startswith(('https://','http://','#','mailto:')) and not (f.parent/u.split('#')[0]).exists():raise ValueError((f,u))
ms=j('contracts/manifest.schema.json')
ps=j('contracts/observations.schema.json')
m=j('fixtures/complete/manifest.json')
jsonschema.validate(m,ms,format_checker=jsonschema.FormatChecker())
jsonschema.validate(j('contracts/observations.example.json'),ps,format_checker=jsonschema.FormatChecker())
for schema in P('contracts').glob('*.openapi.json'):
 x=j(schema)
 validate(x)
 assert x['components']['schemas']['Manifest']=={k:v for k,v in ms.items() if k!='$schema'}
 if 'sync' in schema.name:assert x['components']['schemas']['Page']=={k:v for k,v in ps.items() if k!='$schema'}
print('schemas ok')
g=y('config/project.yaml'); fields=y('contracts/fields.yaml')['fields']
assert g['station']['elevation_m']==3370 and len(fields)==18
for k in ('west','north','cols','rows'):assert g['area'][k]==m['grid'][k]
assert [v['index'] for v in fields]==list(range(18))
for obj in m['objects']:
 f=P('fixtures/complete')/(obj['id']+'.zst')
 assert h(f)==obj['sha256'] and f.stat().st_size==obj['bytes']
 raw=subprocess.check_output(['zstd','-qdc',str(f)])
 assert len(raw)==obj['raw_bytes']
 if obj['id']!='static':
  import numpy as np
  a=np.frombuffer(raw,'<i2').reshape(18,-1)
  assert (a[17]==64).all() and ((a[8]!=-32768)==(a[16]==1)).all()
  assert (a[3]+1>=np.hypot(a[1].astype(float),a[2])).all()
  assert (a[6]>=0).all() and (a[14]<=a[0]).all() and (a[15]>=a[0]).all()
  assert ((a[7]==0)==(a[6]==0)).all()
print('frame checks ok')
for item in j('nwp/fixtures/expected.json'):
 f=P('nwp/fixtures')/item['file'];assert h(f)==item['sha256'] and f.stat().st_size==item['length']
s=P('PLAN.md').read_text()
assert [int(v) for v in re.findall(r'\[[ xX]\] \*\*(\d+)\*\*',s)]==list(range(1,68))
for line in s.splitlines():
 if 'Зависит' in line:assert all(int(k)<int(line[8:10]) for k in re.search(r'Зависит от ([0-9, ]+)',line)[1].split(','))
print('steps ok')
print('nwp fixtures ok')

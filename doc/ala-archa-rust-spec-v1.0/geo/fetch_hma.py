#!/usr/bin/env python3
"""Fetch or verify pinned HMA tiles for the supplied AOIs. Python >=3.10 and curl >=7.83."""
from pathlib import Path
import argparse, getpass, hashlib, json, re, subprocess, tempfile

BASE='https://data.nsidc.earthdatacloud.nasa.gov/nsidc-cumulus-prod-protected/HMA/HMA_DEM8m_MOS/1/2002/01/28/'
META=json.loads(Path(__file__).with_name('sources.json').read_text())
def verify(path,meta):
    if not path.is_file() or path.stat().st_size!=meta['size']:
        raise RuntimeError(f'Invalid file size: {path}')
    digest=hashlib.sha256()
    with path.open('rb') as fd:
        for chunk in iter(lambda:fd.read(1048576),b''):
            digest.update(chunk)
    if digest.hexdigest()!=meta['sha256']:
        raise RuntimeError(f'SHA256 mismatch: {path}')
def safe_target(directory,row):
    name=row['name']
    if not re.fullmatch(r'HMA_DEM8m_MOS_20170716_tile-10[56]\.tif',name) or row['url']!=BASE+name:
        raise ValueError('Unexpected granule path')
    return directory/name

def check_cmr():
    raw=subprocess.check_output(['curl','-q','-fsS','--max-time','50','--proto','=https',META['cmr']])
    current=json.loads(raw)
    items={r['meta']['concept-id']:r['umm'] for r in current['items']}
    if set(items)!=set(r['concept'] for r in META['granules']) or current['hits']!=len(items):
        raise RuntimeError('CMR granules changed, review before updating pins')
    for row in META['granules']:
        rec=items[row['concept']]
        i=rec['DataGranule']['ArchiveAndDistributionInformation'][0]
        if (i['SizeInBytes']!=row['size'] or i['Checksum']['Algorithm']!='SHA256'
            or i['Checksum']['Value']!=row['sha256']
            or row['url'] not in [q['URL'] for q in rec['RelatedUrls'] if q.get('Type')=='GET DATA']):
            raise RuntimeError(f"Metadata changed for {row['name']}")
        print('CMR OK',row['concept'],row['name'],row['size'])

def main():
    ap=argparse.ArgumentParser()
    ap.add_argument('action',choices=['catalog','verify','fetch'])
    ap.add_argument('--dir',type=Path,default=Path('raw-hma'))
    args=ap.parse_args()
    if args.action=='catalog':
        return check_cmr()
    if args.action=='fetch':
        args.dir.mkdir(parents=True,exist_ok=True,mode=0o700)
    token=None
    for row in META['granules']:
        dst=safe_target(args.dir,row)
        if args.action=='fetch' and not dst.exists():
            if not token:
                token=getpass.getpass('Earthdata Login user token: ').strip()
                if not re.fullmatch('[A-Za-z0-9._~+/=-]+',token):
                    raise ValueError('Invalid token format')
            with tempfile.TemporaryDirectory(dir=args.dir) as td:
                tmp=Path(td)/'data.part'
                # No credentials on command line. curl strips Authorization on cross-host redirects.
                subprocess.run(['curl','-q','-fsSL','--proto','=https','--proto-redir','=https',
                                '--max-time','1800','--retry','2','--header','@-','--output',str(tmp),row['url']],
                               input=('Authorization: Bearer '+token+'\n').encode(),check=True)
                verify(tmp,row)
                tmp.replace(dst)
        verify(dst,row)
        print('FILE OK',dst)

if __name__=='__main__':main()

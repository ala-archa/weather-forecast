#!/usr/bin/env python3
"""Offline QA reference for HMA_DEM8m_MOS v1. Explicit EGM2008 correction, no implicit gap-filling."""
from pathlib import Path
import argparse, json
import numpy as np
from osgeo import gdal, osr
import build_demo as geo
from fetch_hma import META, safe_target, verify

def geoid():
    # Undulation N (m). Explicit 2D CRS prevents any automatic vertical shift.
    a=gdal.Warp('',str(geo.DATA/'egm08_window.tif'),format='MEM',
        srcSRS='EPSG:4326',dstSRS='EPSG:32643',outputBounds=geo.BOUNDS,
        width=geo.WIDTH,height=geo.WIDTH,resampleAlg='bilinear',dstNodata=-9999,
        errorThreshold=0,outputType=gdal.GDT_Float32).ReadAsArray()
    if not np.all((a < -20) & (a > -60)):
        raise ValueError('Invalid geoid coverage for this AOI')
    return a

def prepare(ds,out):
    n=geo.WIDTH
    # 100 regular sub-pixel centres, test grid 3 m, area sampling, no apparent 3 m precision.
    x=gdal.Warp('',ds,format='MEM',dstSRS='EPSG:32643',outputBounds=geo.BOUNDS,
        width=n*10,height=n*10,resampleAlg='near',srcNodata=-9999,dstNodata=-9999,
        errorThreshold=0,outputType=gdal.GDT_Float32).ReadAsArray().reshape(n,10,n,10)
    ok=np.isfinite(x)&(x!=-9999)
    count=ok.sum(axis=(1,3),dtype=np.uint8)
    h=x.sum(axis=(1,3),where=ok,dtype=np.float64)/np.maximum(count,1)
    N=geoid()
    H=np.where(count>0,h-N,-9999).astype('<f4')
    out.mkdir(parents=True,exist_ok=True)
    credit="Shean, D. (2017), NSIDC DAAC, doi:10.5067/KXOVQ9L172S2. Data subset transformed to EGM2008 using NGA grid."
    geo.save(out/'hma_egm2008_halo.tif',H,-9999,'HMA height above EGM2008 geoid','m',credit)
    geo.save(out/'valid_pct_halo.tif',count,255,'Valid HMA sample fraction','%',credit)
    geo.save(out/'hma_egm2008.tif',H[geo.CROP],-9999,'HMA height above EGM2008 geoid','m',credit)
    geo.save(out/'valid_pct.tif',count[geo.CROP],255,'Valid HMA sample fraction','%',credit)
    ref=geo.demo()
    q=count[geo.CROP]
    good=q>=80
    dz=(H-ref)[geo.CROP][good]
    summary={'size':geo.W,'valid_ge80pct_cells':int(good.sum()),'missing_cells':int((q==0).sum()),
             'partial_lt80pct_cells':int(((q>0)&(q<80)).sum()),'source_geoid_range_m':[float(N.min()),float(N.max())],
             'H_minus_cop_p05_p50_p95_m':np.percentile(dz,[5,50,95]).tolist() if dz.size else None}
    (out/'qc.json').write_text(json.dumps(summary,indent=2)+'\n')
    print(summary)
    if not good.any():
        raise ValueError('No adequate HMA coverage')
    return H,count

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--dir',type=Path,default=Path('raw-hma'))
    parser.add_argument('--out',type=Path,default=Path('hma-result'))
    parser.add_argument('--domain',choices=geo.DOMAINS,default='compact')
    args=parser.parse_args()
    geo.select(args.domain)
    paths=[]
    for r in META['granules']:
        path=safe_target(args.dir,r)
        verify(path,r)
        ds=gdal.Open(str(path))
        s=ds.GetSpatialRef()
        t=ds.GetGeoTransform()
        if not (s and s.IsProjected() and ds.RasterCount==1 and abs(t[1]-8)<1e-6 and abs(t[5]+8)<1e-6
                and ds.GetRasterBand(1).DataType==gdal.GDT_Float32):
            raise ValueError(f'Unexpected raster geometry {path}')
        paths.append(str(path))
    vrt=gdal.BuildVRT('',paths,srcNodata=-9999,VRTNodata=-9999,strict=True)
    prepare(vrt,args.out)
if __name__=='__main__':
    main()

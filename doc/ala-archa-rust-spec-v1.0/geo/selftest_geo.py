#!/usr/bin/env python3
"""Local-only smoke test for packaged data, geoid correction and file integrity."""
import hashlib
import tempfile
from pathlib import Path
import numpy as np
from osgeo import gdal
import build_demo as geo
import fetch_hma
import prepare_hma

def test(out):
    for key in geo.DOMAINS:
        geo.main(out,key)
        ice='glacier_fraction' if key=='demo' else key+'_glacier'
        for name,fmt,tol in [(key+'_dem','<f4',0.01),(ice,'u1',0)]:
            path=name+('.u8' if fmt=='u1' else '.f32le')
            actual=np.fromfile(out/path,dtype=fmt).reshape(geo.W,geo.W)
            expected=np.fromfile(geo.DATA/path,dtype=fmt).reshape(geo.W,geo.W)
            np.testing.assert_allclose(actual,expected,rtol=0,atol=tol)
            ds=gdal.Open(str(geo.DATA/(name+'.tif')))
            np.testing.assert_array_equal(ds.ReadAsArray(),expected)
            if ds.GetSpatialRef().GetAuthorityCode(None)!='32643':
                raise ValueError('Invalid CRS')
            np.testing.assert_allclose(ds.GetGeoTransform(),[geo.E-geo.W*15,30,0,geo.N+geo.W*15,0,-30],rtol=0,atol=1e-6)
    for row in fetch_hma.META['granules']:
        fetch_hma.safe_target(out,row)
    p=out/'sample'
    p.write_bytes(b'abc')
    sample={'size':3,'sha256':hashlib.sha256(b'abc').hexdigest()}
    fetch_hma.verify(p,sample)
    p.write_bytes(b'abd')
    try:
        fetch_hma.verify(p,sample)
    except RuntimeError:
        pass
    else:
        raise ValueError('Corrupt file accepted')
    geo.select('compact')
    n=geo.WIDTH
    ds=gdal.GetDriverByName('MEM').Create('',n,n,1,gdal.GDT_Float32)
    ds.SetGeoTransform((geo.BOUNDS[0],30,0,geo.BOUNDS[3],0,-30))
    ds.SetProjection(gdal.Open(str(geo.DATA/'compact_dem.tif')).GetProjection())
    ref=geo.demo()
    geoid=prepare_hma.geoid()
    np.testing.assert_allclose(geoid[geo.CROP][17,25],-37.373,atol=0.01)
    ellipsoid=(ref+geoid).astype('<f4')
    ellipsoid[180,190]=-9999
    band=ds.GetRasterBand(1)
    band.WriteArray(ellipsoid)
    band.SetNoDataValue(-9999)
    vrt=gdal.BuildVRT('',[ds],srcNodata=-9999,VRTNodata=-9999,strict=True)
    H,q=prepare_hma.prepare(vrt,out)
    np.testing.assert_allclose(H[q>0],ref[q>0],rtol=0,atol=0.001)
    if q[180,190]!=0 or H[180,190]!=-9999:
        raise ValueError('NoData lost')
    print('PASS: 3 domains, 12 fixture files, checksum failure, synthetic geoid correction and NoData')

if __name__=='__main__':
    with tempfile.TemporaryDirectory(dir='.') as tmp:
        test(Path(tmp))

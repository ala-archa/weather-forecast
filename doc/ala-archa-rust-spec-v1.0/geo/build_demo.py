#!/usr/bin/env python3
"""Offline reference for three frozen test domains. Python 3 + GDAL + NumPy."""
from pathlib import Path
import json, sys, math
from osgeo import gdal, ogr, osr
import numpy as np
gdal.UseExceptions()
ogr.UseExceptions()
osr.UseExceptions()
DATA = Path(__file__).resolve().parent / "data"
DX, HALO = 30, 167
DOMAINS={'demo':(461316,4709280,167),'compact':(463056,4707300,167),'wide':(463071,4707315,334)}

def select(key):
    global E,N,W,WIDTH,BOUNDS,CROP
    E,N,W=DOMAINS[key]
    WIDTH = W + 2 * HALO
    edge = WIDTH*DX/2
    BOUNDS = (E-edge, N-edge, E+edge, N+edge)
    CROP = np.s_[HALO:HALO+W, HALO:HALO+W]

def save(path, data, nodata, desc, unit, source):
    h,w = data.shape
    assert w == h and w in [W,WIDTH]
    ds = gdal.GetDriverByName('GTiff').Create(str(path), w,h,1,
        gdal.GDT_Byte if data.dtype == np.uint8 else gdal.GDT_Float32,
        options=['COMPRESS=DEFLATE','PREDICTOR=2'])
    ds.SetGeoTransform([E-w*DX/2,DX,0,N+h*DX/2,0,-DX])
    srs=osr.SpatialReference()
    srs.ImportFromEPSG(32643)
    ds.SetProjection(srs.ExportToWkt())
    ds.SetMetadataItem("SOURCE", source)
    b=ds.GetRasterBand(1)
    b.SetNoDataValue(nodata)
    b.SetDescription(desc)
    b.SetUnitType(unit)
    b.WriteArray(data)
    b.FlushCache()
    b=ds=None

def demo():
    a = gdal.Warp('',str(DATA/'cop_all.tif'),format='MEM',dstSRS='EPSG:32643',
        outputBounds=BOUNDS,width=WIDTH,height=WIDTH,errorThreshold=0,
        resampleAlg='average',srcNodata=0,dstNodata=-9999,outputType=gdal.GDT_Float32).ReadAsArray()
    if not (np.isfinite(a).all() and (a>0).all()):
        raise ValueError('Incomplete DEM, inspect source extent')
    return a

def mask():
    # Each of 100 sub-pixels is tested at its centre, overlap counts once.
    ds = gdal.VectorTranslate('',str(DATA/'rgi_all.geojson'),format='Memory',dstSRS='EPSG:32643')
    ly=ds.GetLayer(0)
    if ly.GetFeatureCount()!=141 or any(not f.GetGeometryRef().IsValid() for f in ly):
        raise ValueError('Unexpected or invalid RGI geometry')
    ly.ResetReading()
    h=gdal.GetDriverByName('MEM').Create('',WIDTH*10,WIDTH*10,1,gdal.GDT_Byte)
    h.SetProjection(ly.GetSpatialRef().ExportToWkt())
    h.SetGeoTransform([BOUNDS[0],3,0,BOUNDS[3],0,-3])
    h.GetRasterBand(1).Fill(0)
    gdal.RasterizeLayer(h,[1],ly,burn_values=[1])
    x = h.ReadAsArray().reshape(WIDTH,10,WIDTH,10).sum(axis=(1,3),dtype=np.uint8)
    return x

def main(out, key):
    select(key)
    dem_key = key+'_dem'
    ice_key = 'glacier_fraction' if key=='demo' else key+'_glacier'

    out.mkdir(exist_ok=True,parents=True)
    a = demo()[CROP]
    m = mask()[CROP]
    credit=(DATA/'COP_NOTICE.txt').read_text().strip()
    save(out/(dem_key+'.tif'),a,-9999,'Test DSM, EGM2008','m',credit)
    save(out/(ice_key+'.tif'),m,255,'RGI 7.0 historical ice fraction','%', 'RGI 7.0 Consortium 2023, doi:10.5067/f6jmovy5navz, CC BY 4.0. Reprojected, rasterized.')
    a.astype('<f4').tofile(out/(dem_key+'.f32le'))
    m.tofile(out/(ice_key+'.u8'))
    print(json.dumps(dict(dem_min=float(a.min()),dem_max=float(a.max()),domain=key,
        glacier_fraction=float(m.mean()/100),
        glacier_area_m2=int(m.sum())*9,glacier_cells=int((m>0).sum())),indent=2))

if __name__=='__main__':
    for key in DOMAINS:
        main(Path(sys.argv[1] if len(sys.argv)>1 else 'build-demo'), key)

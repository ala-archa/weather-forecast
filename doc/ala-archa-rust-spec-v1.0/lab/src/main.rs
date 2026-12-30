//! Generator of a test publication. Strictly synthetic meteorology.
use ala_contract_lab::*;
use std::{fs, path::Path, process::Command};
fn emit(dir: &Path, id: &str, words: &[i16]) -> String {
    let raw = dir.join(format!("{id}.bin"));
    let out = dir.join(format!("{id}.zst"));
    let v: Vec<u8> = words.iter().flat_map(|q| q.to_le_bytes()).collect();
    fs::write(&raw, &v).unwrap();
    assert!(Command::new("zstd")
        .args(["-q", "-3", "-f"])
        .arg(&raw)
        .arg("-o")
        .arg(&out)
        .status()
        .unwrap()
        .success());
    let b = fs::metadata(&out).unwrap().len();
    let r = Command::new("sha256sum").arg(&out).output().unwrap();
    assert!(r.status.success());
    let hash = String::from_utf8(r.stdout[..64].to_vec()).unwrap();
    fs::remove_file(raw).unwrap();
    format!(
        r#"{{"id":"{id}","bytes":{b},"raw_bytes":{},"sha256":"{hash}"}}"#,
        v.len()
    )
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    assert_eq!(
        a.len(),
        3,
        "cargo run --release --offline -- ../geo/data /path/to/NEW-dir"
    );
    let src = Path::new(&a[1]);
    let out = Path::new(&a[2]);
    fs::create_dir(out).expect("new target directory required");
    let z: Vec<_> = fs::read(src.join("compact_dem.f32le"))
        .unwrap()
        .chunks_exact(4)
        .map(|x| f32::from_le_bytes(x.try_into().unwrap()) as f64)
        .collect();
    let ice = fs::read(src.join("compact_glacier.u8")).unwrap();
    assert_eq!(z.len(), N);
    assert_eq!(ice.len(), N);
    let mut geo = vec![BAD; 2 * N];
    for i in 0..N {
        if z[i] > 0. {
            geo[i] = quant(z[i], 1.)
        }
        if ice[i] <= 100 {
            geo[i + N] = ice[i] as i16
        }
    }
    let mut records = vec![emit(out, "static", &geo)];
    for h in 0..84 {
        let mut v = vec![BAD; N * FIELDS];
        let time = h as f64;
        let day = ((time - 9.) * std::f64::consts::TAU / 24.).cos();
        for i in 0..N {
            let height = z[i];
            if height <= 0. {
                continue;
            }
            let x = (i % W) as f64 / 166.;
            let y = (i / W) as f64 / 166.;
            let front = ((time - 9. * x + 3. * y) / 6.).sin();
            let t = 0.2 + 4. * day + 1.2 * front - 0.006 * (height - 3370.);
            let u = 5. + 3. * front + 5. * y;
            let w = -1.5 + 3. * day + 2. * x;
            let speed = u.hypot(w);
            let pr = (front - 0.22).max(0.) * 2.;
            let ph = if pr < 0.005 {
                0
            } else if t < 0.5 {
                3
            } else if t > 1.5 {
                1
            } else {
                2
            };
            let zero = 3370. + (0.2 + 4. * day + 1.2 * front) / 0.006;
            let (sl, st) = if ph == 0 {
                (BAD, 5)
            } else {
                (quant(zero - 250., 1.), 1)
            };
            let fields = [
                quant(t, 10.),
                quant(u, 10.),
                quant(w, 10.),
                quant(1.35 * speed + 2., 10.),
                quant(65. + 30. * front, 1.),
                quant(1013.25 * (-height / 8100.).exp(), 10.),
                quant(pr, 100.),
                ph,
                sl,
                quant(zero, 1.),
                quant(55. + 40. * front, 1.),
                quant(0.46 + 0.43 * front, 100.),
                quant(0.15 + 0.11 * front, 100.),
                chill(t, speed).map_or(BAD, |q| quant(q, 10.)),
                quant(t - 1.6, 10.),
                quant(t + 1.6, 10.),
                st,
                64,
            ];
            for (n, q) in fields.iter().enumerate() {
                v[n * N + i] = *q;
            }
        }
        records.push(emit(out, &format!("h{h:03}"), &v));
    }
    let manifest = format!(
        r#"{{
 "schema":1,"kind":"synthetic","stream":"demo-compact-v1","seq":1,
 "anchor":"2026-01-01T00:00:00Z","cutoff":"2026-01-01T00:00:00Z","generated":"2026-01-01T00:02:00Z",
 "hours":84,"grid":{{"epsg":32643,"west":460551,"north":4709805,"size":30,"cols":167,"rows":167}},
 "algorithm":"synthetic-v1","terrain":"cop30-demo-rgi7","sources":[{{"id":"synthetic","init":"2026-01-01T00:00:00Z","ready":"2026-01-01T00:00:00Z"}}],
 "objects":[{}]
}}"#,
        records.join(",\n")
    );
    fs::write(out.join("manifest.json"), manifest).unwrap();
    println!(
        "Synthetic test data, {} frames in {:?}",
        records.len() - 1,
        out
    );
}

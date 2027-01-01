// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io;
use std::path::Path;

use ala::domain::Sha256Digest;
use ala::wire::{
    Hour, Manifest, OBJECT_MAX_BYTES, Object, ObjectEntry, ObjectError, ObjectId, Packed,
    PlaneError, Static, VerifiedRelease, VerifyError,
};

const STATIC_BYTES: usize = 220_900;

fn complete() -> &'static Path {
    lab::samples::release().unwrap()
}

fn manifest() -> Manifest {
    Manifest::parse(fs::read(complete().join("manifest.json")).unwrap()).unwrap()
}

fn read_from(dir: &'static Path) -> impl Fn(&ObjectEntry) -> io::Result<Vec<u8>> {
    move |entry| fs::read(dir.join(format!("{}.zst", entry.id)))
}

/// Correct description of the given bytes, so that only the frame can be wrong.
fn unpack(bytes: &[u8]) -> Result<Object, ObjectError> {
    let entry = ObjectEntry {
        id: ObjectId::Static,
        bytes: bytes.len().try_into().unwrap(),
        raw_bytes: STATIC_BYTES,
        sha256: Sha256Digest::of(bytes),
    };
    entry.unpack(bytes)
}

fn compress(raw: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(raw, 3).unwrap()
}

/// Frame of uncompressed blocks with a header that encoders do not write.
fn frame(window_log: u8, dictionary: u8, raw: &[u8]) -> Vec<u8> {
    let size = u32::try_from(raw.len()).unwrap();
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
    // Four bytes of the size, a window, and one byte of the dictionary if it is used.
    frame.push(0x80 | u8::from(dictionary != 0));
    frame.push((window_log - 10) << 3);
    if dictionary != 0 {
        frame.push(dictionary);
    }
    frame.extend(size.to_le_bytes());
    let mut parts = raw.chunks(128 << 10).peekable();
    while let Some(part) = parts.next() {
        let last = u32::from(parts.peek().is_none());
        let header = last | u32::try_from(part.len()).unwrap() << 3;
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(part);
    }
    frame
}

#[test]
fn complete_release_is_verified() {
    let source = manifest();
    let mut read = Vec::new();
    let files = read_from(complete());
    let release = VerifiedRelease::check(source.clone(), |entry| {
        read.push(entry.id.to_string());
        files(entry)
    })
    .unwrap();
    assert_eq!(release.manifest(), &source);
    assert_eq!(read.len(), 85);
    assert_eq!(
        (&*read[0], &*read[1], &*read[84]),
        ("static", "h000", "h083")
    );
}

#[test]
fn fragment_is_not_a_release() {
    // Only the first objects, like in the example of the specification.
    let files = read_from(complete());
    let result = VerifiedRelease::check(manifest(), |entry| match entry.id.to_string().as_str() {
        "static" | "h000" | "h001" => files(entry),
        _ => Err(io::ErrorKind::NotFound.into()),
    });
    match result {
        Err(VerifyError::Missing(id)) => assert_eq!(id.to_string(), "h002"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn release_survives_packing_again() {
    let source = manifest();
    let files = read_from(complete());
    let packed: Vec<_> = (0..)
        .zip(source.objects())
        .map(
            |(position, entry)| match entry.unpack(&files(entry).unwrap()).unwrap() {
                Object::Static(planes) => Packed::of_static(&planes).unwrap(),
                Object::Hour(planes) => Packed::of_hour(position - 1, &planes).unwrap(),
            },
        )
        .collect();
    let entries = packed.iter().map(|object| object.entry.clone()).collect();
    let manifest = Manifest::build(source.release().clone(), entries).unwrap();
    let mut objects = packed.iter();
    VerifiedRelease::check(manifest, |_| Ok(objects.next().unwrap().bytes.clone())).unwrap();
}

#[test]
fn damaged_objects_are_refused() {
    let source = manifest();
    let entry = &source.objects()[0];
    let bytes = read_from(complete())(entry).unwrap();
    assert!(entry.unpack(&bytes).is_ok());

    let mut long = bytes.clone();
    long.push(0);
    for wrong in [&bytes[..bytes.len() - 1], &long, &[]] {
        let result = entry.unpack(wrong);
        assert!(matches!(result, Err(ObjectError::Length { .. })));
    }
    for at in [0, bytes.len() / 2, bytes.len() - 1] {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        assert!(matches!(entry.unpack(&changed), Err(ObjectError::Digest)));
    }

    // The error of a whole release names the object.
    let result = VerifiedRelease::check(source, |entry| {
        let mut bytes = read_from(complete())(entry)?;
        if entry.id != ObjectId::Static {
            bytes[100] ^= 1;
        }
        Ok(bytes)
    });
    match result {
        Err(VerifyError::Invalid { id, .. }) => assert_eq!(id.to_string(), "h000"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_one_exact_frame_is_accepted() {
    let raw = vec![0; STATIC_BYTES];
    let good = compress(&raw);
    assert!(unpack(&good).is_ok());

    for size in [1, good.len() / 2, good.len() - 1] {
        assert!(unpack(&good[..size]).is_err(), "{size}");
    }
    let skippable = [0x50, 0x2a, 0x4d, 0x18, 1, 0, 0, 0, 7];
    for tail in [&good[..], &skippable, &[0]] {
        let bytes = [&good, tail].concat();
        match unpack(&bytes) {
            Err(ObjectError::Tail(size)) => assert_eq!(size, tail.len()),
            other => panic!("{:?}", other.err()),
        }
    }
    for bytes in [&[skippable.as_slice(), &good].concat(), &raw, &vec![]] {
        assert!(matches!(unpack(bytes), Err(ObjectError::NotAFrame)));
    }

    let short = compress(&raw[1..]);
    assert!(matches!(unpack(&short), Err(ObjectError::Frame(_))));
    for size in [STATIC_BYTES + 1, 50_000_000] {
        let bomb = compress(&vec![0; size]);
        assert!(bomb.len() < 10_000);
        assert!(matches!(
            unpack(&bomb),
            Err(ObjectError::TooMuchData(STATIC_BYTES))
        ));
    }
}

#[test]
fn window_and_dictionary_are_checked_in_the_header() {
    let raw = vec![0; STATIC_BYTES];
    assert!(unpack(&frame(21, 0, &raw)).is_ok());
    assert!(matches!(
        unpack(&frame(22, 0, &raw)),
        Err(ObjectError::Window(4_194_304))
    ));
    assert!(matches!(
        unpack(&frame(21, 7, &raw)),
        Err(ObjectError::Dictionary)
    ));
}

#[test]
fn checksum_inside_the_frame_is_written_and_checked() {
    let mut bytes = Packed::of_static(&Static::missing()).unwrap().bytes;
    assert!(unpack(&bytes).is_ok());
    *bytes.last_mut().unwrap() ^= 1;
    assert!(matches!(unpack(&bytes), Err(ObjectError::Frame(_))));
}

#[test]
fn numbers_of_an_object_are_checked() {
    let mut raw = vec![0; STATIC_BYTES];
    raw[STATIC_BYTES - 2] = 101;
    assert!(matches!(
        unpack(&compress(&raw)),
        Err(ObjectError::Planes(PlaneError::Forbidden { .. }))
    ));
}

#[test]
fn the_worst_hour_fits_into_the_limit() {
    // Numbers of a simple generator, no field restricts them before packing.
    let mut state = 1_u64;
    let noise: Vec<_> = (0..Hour::BYTES)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[3]
        })
        .collect();
    let size = compress(&noise).len();
    assert!(
        size > Hour::BYTES && size < OBJECT_MAX_BYTES as usize,
        "{size}"
    );
    assert!(Packed::of_hour(83, &Hour::missing()).is_ok());
    assert!(Packed::of_hour(84, &Hour::missing()).is_err());
}

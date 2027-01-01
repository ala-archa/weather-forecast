// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::LazyLock;

use ala::domain::{Mode, Seq, UtcInstant};
use ala::geo::{Grid, Zone};
use ala::wire::{AdmissionError, Expected, MANIFEST_MAX_BYTES, Manifest, ManifestError, ObjectId};
use serde_json::{Value, json};

/// Example of the specification, for its smaller grid.
const REFERENCE: &str =
    include_str!("../../../doc/ala-archa-rust-spec-v1.0/fixtures/manifest.demo.json");

/// The same text with the grid of the product and the sizes that follow from it.
static DEMO: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut text = REFERENCE.to_owned();
    for (old, new) in [
        (r#""west":460551"#, r#""west":459531"#),
        (r#""north":4709805"#, r#""north":4710825"#),
        (r#""cols":167,"rows":167"#, r#""cols":235,"rows":235"#),
        (r#""raw_bytes":111556"#, r#""raw_bytes":220900"#),
        (r#""raw_bytes":1004004"#, r#""raw_bytes":1988100"#),
    ] {
        assert!(text.contains(old), "{old}");
        text = text.replace(old, new);
    }
    text.into_bytes()
});

fn demo() -> Value {
    serde_json::from_slice(&DEMO).unwrap()
}

#[test]
fn release_of_the_earlier_grid_is_refused_as_such() {
    let refused = Manifest::parse(REFERENCE.as_bytes().to_vec());
    assert!(matches!(refused, Err(ManifestError::Grid)));
}

fn parse(value: &Value) -> Result<Manifest, ManifestError> {
    Manifest::parse(serde_json::to_vec(value).unwrap())
}

/// Error after replacing one value of the example.
fn error(path: &str, value: Value) -> ManifestError {
    let mut manifest = demo();
    *manifest.pointer_mut(path).unwrap() = value;
    parse(&manifest).expect_err(path)
}

fn accepts(path: &str, value: Value) {
    let mut manifest = demo();
    *manifest.pointer_mut(path).unwrap() = value;
    parse(&manifest).unwrap();
}

/// Example with another number of hours.
fn with_hours(hours: usize) -> Value {
    let mut manifest = demo();
    manifest["hours"] = json!(hours);
    let objects = manifest["objects"].as_array_mut().unwrap();
    let last = objects.last().unwrap().clone();
    objects.resize(hours + 1, last);
    manifest
}

#[test]
fn example_is_read_with_its_exact_bytes() {
    let manifest = Manifest::parse(DEMO.to_vec()).unwrap();
    assert_eq!(manifest.body(), &**DEMO);
    assert_eq!(
        manifest.sha256().to_string(),
        "cbd23a6f83e42444be7675973ad6bbe9bbbc6b8608abde333864d2da176ea8c7"
    );
    let release = manifest.release();
    assert_eq!(release.mode, Mode::Synthetic);
    assert_eq!(release.stream.as_str(), "demo-compact-v1");
    assert_eq!(release.seq, Seq::FIRST);
    assert_eq!(release.anchor.to_string(), "2026-01-01T00:00:00Z");
    assert_eq!(release.generated.to_string(), "2026-01-01T00:02:00Z");
    assert_eq!(release.grid, Grid::new(Zone::DEFAULT, 459_531, 4_710_825));
    assert_eq!((manifest.hours(), manifest.objects().len()), (84, 85));

    let again = Manifest::build(release.clone(), manifest.objects().to_vec()).unwrap();
    assert_eq!(again.release(), release);
    assert_eq!(again.objects(), manifest.objects());
}

#[test]
fn structure_follows_the_schema() {
    for path in ["", "/grid", "/sources/0", "/objects/0"] {
        let original = demo();
        let object = original.pointer(path).unwrap().as_object().unwrap();

        let mut extra = original.clone();
        extra.pointer_mut(path).unwrap()["extra"] = json!(1);
        assert!(parse(&extra).is_err(), "{path} extra");

        // An array of the values in the order of the fields.
        let values = Value::Array(object.values().cloned().collect());
        let mut array = original.clone();
        *array.pointer_mut(path).unwrap() = values;
        assert!(parse(&array).is_err(), "{path} as an array");

        for (key, value) in object {
            let mut missing = original.clone();
            let target = missing.pointer_mut(path).unwrap();
            target.as_object_mut().unwrap().remove(key);
            assert!(parse(&missing).is_err(), "{path}/{key} missing");

            for wrong in [json!(null), json!(true), json!(1.5), json!([]), json!({})] {
                error(&format!("{path}/{key}"), wrong);
            }

            let text = object_text(object);
            let pair = format!("{}:{value}", json!(key));
            let repeated = text.replacen(&pair, &format!("{pair},{pair}"), 1);
            assert_ne!(text, repeated);
            let body = original.to_string().replacen(&text, &repeated, 1);
            assert!(Manifest::parse(body.into()).is_err(), "{path}/{key} twice");
        }
    }
}

fn object_text(object: &serde_json::Map<String, Value>) -> String {
    Value::Object(object.clone()).to_string()
}

#[test]
fn arrays_in_the_order_of_fields_are_refused() {
    let grid = json!([32643, 459_531, 4_710_825, 30, 235, 235]);
    assert!(matches!(error("/grid", grid), ManifestError::Json(_)));
    let time = "2026-01-01T00:00:00Z";
    let source = json!(["synthetic", time, time]);
    assert!(matches!(
        error("/sources/0", source),
        ManifestError::Json(_)
    ));
    let mode = json!({ "synthetic": null });
    assert!(matches!(error("/kind", mode), ManifestError::Json(_)));
}

#[test]
fn text_around_the_document_is_limited() {
    let mut body = DEMO.to_vec();
    body.resize(MANIFEST_MAX_BYTES, b' ');
    assert!(Manifest::parse(body.clone()).is_ok());
    body.push(b' ');
    assert!(matches!(
        Manifest::parse(body),
        Err(ManifestError::TooLarge(65_537))
    ));
    for tail in ["{}", "x", "\0"] {
        let body = [DEMO.as_slice(), tail.as_bytes()].concat();
        assert!(Manifest::parse(body).is_err(), "{tail}");
    }
    assert!(Manifest::parse(Vec::new()).is_err());
    assert!(Manifest::parse(DEMO[..DEMO.len() / 2].to_vec()).is_err());
    let mut body = DEMO.to_vec();
    let at = body.windows(4).position(|part| part == b"demo").unwrap();
    body[at] = 0xff;
    assert!(Manifest::parse(body).is_err());
}

#[test]
fn values_have_bounds() {
    accepts("/seq", json!((1_u64 << 53) - 1));
    for seq in [
        json!(0),
        json!(-1),
        json!(1_u64 << 53),
        json!(1.0),
        json!("1"),
    ] {
        error("/seq", seq);
    }
    assert!(matches!(
        error("/schema", json!(2)),
        ManifestError::Schema(2)
    ));
    for (path, value) in [
        ("/grid/epsg", json!(0)),
        ("/grid/epsg", json!(4326)),
        ("/grid/epsg", json!(32_600)),
        ("/grid/epsg", json!(32_661)),
        ("/grid/epsg", json!(32_743)),
        ("/grid/size", json!(31)),
        ("/grid/cols", json!(234)),
        ("/grid/rows", json!(167)),
        ("/grid/west", json!(99_999)),
        ("/grid/west", json!(900_001)),
        ("/grid/north", json!(10_000_001)),
    ] {
        assert!(matches!(error(path, value), ManifestError::Grid), "{path}");
    }
    for name in ["", "a b", "../x", "имя", &"x".repeat(81)] {
        for path in ["/algorithm", "/terrain", "/stream", "/sources/0/id"] {
            error(path, json!(name));
        }
    }
    accepts("/terrain", json!("x".repeat(80)));
    error("/kind", json!("Synthetic"));
}

#[test]
fn times_keep_their_order() {
    let start = json!("2026-01-01T00:00:00Z");
    for (path, good, bad) in [
        (
            "/generated",
            start.clone(),
            "2025-12-31T23:59:59.999999999Z",
        ),
        (
            "/sources/0/ready",
            start.clone(),
            "2026-01-01T00:00:00.000000001Z",
        ),
        (
            "/sources/0/init",
            start.clone(),
            "2026-01-01T00:00:00.000000001Z",
        ),
    ] {
        accepts(path, good);
        let error = error(path, json!(bad));
        assert!(
            matches!(
                error,
                ManifestError::Generated | ManifestError::SourceTime(_)
            ),
            "{path}: {error}"
        );
    }
    for path in ["/cutoff", "/anchor"] {
        let later = json!("2026-01-01T01:00:00Z");
        assert!(matches!(error(path, later), ManifestError::Cutoff));
    }
    let mut both = demo();
    both["anchor"] = json!("2026-01-01T00:00:01Z");
    both["cutoff"] = both["anchor"].clone();
    assert!(parse(&both).is_err());
    for text in [
        "2026-01-01T00:02:00+00:00",
        "2026-01-01T00:02:00",
        "2026-02-30T00:00:00Z",
    ] {
        error("/generated", json!(text));
    }

    // Fractions are kept, not cut.
    let mut exact = demo();
    exact["generated"] = json!("2026-01-01T00:02:00.25Z");
    let generated = parse(&exact).unwrap().release().generated;
    assert_eq!(generated.to_string(), "2026-01-01T00:02:00.25Z");
}

#[test]
fn sources_are_unique_runs() {
    let run =
        |id: &str, init: &str| json!({"id": id, "init": init, "ready": "2026-01-01T00:00:00Z"});
    let early = "2025-12-31T18:00:00Z";
    let late = "2025-12-31T12:00:00Z";
    accepts(
        "/sources",
        json!([run("a", early), run("a", late), run("b", early)]),
    );
    let repeated = json!([
        run("a", early),
        run("b", early),
        run("a", "2025-12-31T18:00:00.0Z")
    ]);
    assert!(matches!(
        error("/sources", repeated),
        ManifestError::RepeatedSource(_)
    ));
    let many = |count: usize| {
        let runs = (0..count).map(|number| run(&format!("s{number}"), early));
        Value::Array(runs.collect())
    };
    accepts("/sources", many(80));
    for count in [0, 81] {
        assert!(matches!(
            error("/sources", many(count)),
            ManifestError::SourceCount(_)
        ));
    }
}

#[test]
fn objects_stand_in_their_order() {
    for hours in [72, 84] {
        let mut manifest = with_hours(hours);
        for (hour, object) in manifest["objects"].as_array_mut().unwrap()[1..]
            .iter_mut()
            .enumerate()
        {
            object["id"] = json!(format!("h{hour:03}"));
        }
        assert_eq!(parse(&manifest).unwrap().hours(), hours);
    }
    for hours in [0, 71, 85] {
        assert!(matches!(
            parse(&with_hours(hours)),
            Err(ManifestError::Hours(_) | ManifestError::Json(_))
        ));
    }
    for hours in [72, 83] {
        assert!(matches!(
            error("/hours", json!(hours)),
            ManifestError::ObjectCount { .. }
        ));
    }

    let mut swapped = demo();
    swapped["objects"].as_array_mut().unwrap().swap(4, 5);
    let mut no_static = demo();
    no_static["objects"][0] = no_static["objects"][1].clone();
    let mut repeated = demo();
    repeated["objects"][7] = repeated["objects"][6].clone();
    let mut last_static = demo();
    last_static["objects"][84] = last_static["objects"][0].clone();
    for manifest in [swapped, no_static, repeated, last_static] {
        assert!(matches!(
            parse(&manifest),
            Err(ManifestError::ObjectOrder { .. })
        ));
    }
    for id in [
        "h084",
        "h100",
        "h0000",
        "h00",
        "H000",
        "h+01",
        "",
        "static.zst",
    ] {
        assert!(matches!(
            error("/objects/84/id", json!(id)),
            ManifestError::Json(_)
        ));
    }
}

#[test]
fn sizes_are_limited_before_any_transfer() {
    accepts("/objects/3/bytes", json!(2_100_000));
    for (path, value) in [
        ("/objects/3/bytes", 0),
        ("/objects/3/bytes", 2_100_001),
        ("/objects/3/raw_bytes", 220_900),
        ("/objects/3/raw_bytes", 1_988_101),
        ("/objects/0/raw_bytes", 1_988_100),
    ] {
        assert!(matches!(
            error(path, json!(value)),
            ManifestError::ObjectSize(_)
        ));
    }
    for digest in ["", "0", &"A".repeat(64), &"g".repeat(64)] {
        error("/objects/3/sha256", json!(digest));
    }
}

#[test]
fn a_node_takes_only_its_own_current_releases() {
    let manifest = Manifest::parse(DEMO.to_vec()).unwrap();
    let own = Expected {
        mode: Mode::Synthetic,
        stream: "demo-compact-v1".parse().unwrap(),
        grid: Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
    };
    let admit = |expected: &Expected, now: &str| {
        let now: UtcInstant = now.parse().unwrap();
        manifest.admit(expected, now, 120)
    };
    let generated: UtcInstant = "2026-01-01T00:02:00Z".parse().unwrap();
    for (now, result) in [
        ("2026-01-01T00:02:00Z", Ok(())),
        ("2026-01-01T00:00:00Z", Ok(())),
        (
            "2025-12-31T23:59:59.999999999Z",
            Err(AdmissionError::Future(generated)),
        ),
        ("2026-01-04T11:59:59.999999999Z", Ok(())),
        ("2026-01-04T12:00:00Z", Err(AdmissionError::Expired)),
    ] {
        assert_eq!(admit(&own, now), result, "{now}");
    }

    let now = "2026-01-01T00:02:00Z";
    for mode in [Mode::Shadow, Mode::Operational] {
        let other = Expected {
            mode,
            ..own.clone()
        };
        let refused = Err(AdmissionError::Mode(Mode::Synthetic));
        assert_eq!(admit(&other, now), refused);
    }
    let other = Expected {
        stream: "demo-compact-v2".parse().unwrap(),
        ..own.clone()
    };
    assert!(matches!(admit(&other, now), Err(AdmissionError::Stream(_))));
    let other = Expected {
        grid: Grid::new(Zone::DEFAULT, 459_531, 4_710_855),
        ..own
    };
    assert_eq!(admit(&other, now), Err(AdmissionError::Grid));
}

/// Every pattern of an object name in a document.
fn id_patterns<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| id_patterns(item, found)),
        Value::Object(items) => {
            if let Some(pattern) = items.get("pattern").and_then(Value::as_str)
                && pattern.contains("static")
            {
                found.push(pattern);
            }
            items.values().for_each(|item| id_patterns(item, found));
        }
        _ => {}
    }
}

#[test]
fn contracts_agree_with_each_other_and_with_the_code() {
    let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let mut schema = read(include_str!("../../../contracts/manifest.schema.json"));
    let map = read(include_str!("../../../contracts/map.openapi.json"));
    let sync = read(include_str!("../../../contracts/sync.openapi.json"));

    let mut patterns = Vec::new();
    for document in [&schema, &map, &sync] {
        id_patterns(document, &mut patterns);
    }
    assert_eq!(patterns, ["^(static|h0([0-7][0-9]|8[0-3]))$"; 5]);
    for number in 0..100 {
        let id = format!("h{number:03}").parse::<ObjectId>();
        assert_eq!(id.is_ok(), number <= 83, "{number}");
    }

    schema.as_object_mut().unwrap().remove("$schema");
    for document in [&map, &sync] {
        assert_eq!(document["components"]["schemas"]["Manifest"], schema);
    }
}

/// The example was written before there was a choice of zones.
#[test]
fn manifest_of_the_first_zone_keeps_its_bytes() {
    let manifest = Manifest::parse(DEMO.to_vec()).unwrap();
    assert_eq!(manifest.release().grid.zone(), Zone::DEFAULT);
    let again = Manifest::build(manifest.release().clone(), manifest.objects().to_vec());
    let written = String::from_utf8(again.unwrap().body().to_vec()).unwrap();
    assert!(written.contains(
        r#""grid":{"epsg":32643,"west":459531,"north":4710825,"size":30,"cols":235,"rows":235},"#
    ));
    assert_eq!(serde_json::from_str::<Value>(&written).unwrap(), demo());
}

#[test]
fn zone_of_the_grid_goes_with_the_release() {
    let grid_rule = |document: &str, path: &str| {
        let document: Value = serde_json::from_str(document).unwrap();
        document.pointer(path).unwrap().clone()
    };
    let rule = grid_rule(
        include_str!("../../../contracts/manifest.schema.json"),
        "/properties/grid/properties/epsg",
    );
    assert_eq!(
        rule,
        json!({ "type": "integer", "minimum": 32_601, "maximum": 32_660 })
    );
    for code in [32_601, 32_644, 32_660] {
        let mut body = demo();
        body["grid"]["epsg"] = json!(code);
        let manifest = parse(&body).unwrap();
        let grid = manifest.release().grid;
        assert_eq!(grid.zone().epsg(), code);
        let again = Manifest::build(manifest.release().clone(), manifest.objects().to_vec());
        assert_eq!(again.unwrap().release(), manifest.release());

        // Both nodes must have the same zone, equal metres do not help.
        let own = Expected {
            mode: Mode::Synthetic,
            stream: "demo-compact-v1".parse().unwrap(),
            grid,
        };
        let now = "2026-01-01T00:02:00Z".parse().unwrap();
        assert_eq!(manifest.admit(&own, now, 120), Ok(()));
        let other = Expected {
            grid: Grid::new(Zone::DEFAULT, grid.west(), grid.north()),
            ..own
        };
        let refused = Err(AdmissionError::Grid);
        assert_eq!(manifest.admit(&other, now, 120), refused, "{code}");
    }
}

#[test]
fn way_of_the_wind_may_be_left_out_but_not_empty() {
    let plain = Manifest::parse(DEMO.to_vec()).unwrap();
    assert_eq!(plain.release().wind, None);
    // Without it nothing in the document tells about it.
    let again = Manifest::build(plain.release().clone(), plain.objects().to_vec()).unwrap();
    assert!(!String::from_utf8_lossy(again.body()).contains("wind"));

    let named = |wind: Value| {
        let mut manifest = demo();
        manifest["wind"] = wind;
        parse(&manifest)
    };
    let manifest = named(json!("relief-0123456789ab")).unwrap();
    let release = manifest.release();
    assert_eq!(release.wind.as_deref(), Some("relief-0123456789ab"));
    let again = Manifest::build(release.clone(), manifest.objects().to_vec()).unwrap();
    assert_eq!(again.release(), release);
    for wrong in [json!(null), json!(""), json!("a b"), json!(1), json!([])] {
        assert!(named(wrong.clone()).is_err(), "{wrong}");
    }
}

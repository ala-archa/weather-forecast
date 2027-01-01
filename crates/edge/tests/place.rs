//! What the map tells about its area, and the background that has to lie under it.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::process::Command;

use common::complete;
use common::map::{Map, another_place, copy_background, schema, set_background};
use serde_json::{Value, json};

const PLACE: &str = "/map/v1/place";

fn place_of(map: &Map) -> Value {
    let answer = map.request("GET", PLACE);
    assert_eq!(answer.code, 200, "{}", answer.body);
    let place = serde_json::from_str(&answer.body).unwrap();
    follows(&place, &schema("Place"), "place");
    place
}

/// The rules that this schema uses, without the patterns.
fn follows(value: &Value, rule: &Value, name: &str) {
    match rule["type"].as_str().unwrap() {
        "object" => {
            assert_eq!(rule["additionalProperties"], false);
            let (fields, rules) = (value.as_object().unwrap(), &rule["properties"]);
            assert_eq!(rule["required"].as_array().unwrap().len(), fields.len());
            assert_eq!(rules.as_object().unwrap().len(), fields.len(), "{name}");
            for (name, value) in fields {
                follows(value, &rules[name], name);
            }
        }
        "string" => assert!(!value.as_str().unwrap().is_empty(), "{name}"),
        kind => {
            assert!(kind == "number" || value.is_u64(), "{name}");
            let number = value.as_f64().unwrap();
            assert!(number >= rule["minimum"].as_f64().unwrap(), "{name}");
            assert!(rule["maximum"].as_f64().is_none_or(|most| number <= most));
        }
    }
}

/// What the page has for its programs.
fn told(html: &str) -> &str {
    let (_, rest) = html.split_once("id=\"place-data\">").unwrap();
    rest.split_once("</script>").unwrap().0
}

fn base_of(map: &Map) -> Value {
    serde_json::from_str(&map.request("GET", "/assets/base.json").body).unwrap()
}

/// Address of a file that is kept for ever.
fn address(map: &Map) -> String {
    let html = map.request("GET", "/").body;
    let (_, rest) = html.split_once("/assets/").unwrap();
    rest.split_once('/').unwrap().0.to_owned()
}

#[test]
fn place_is_that_of_the_settings() {
    let map = Map::start("place-usual");
    let place = place_of(&map);
    assert_eq!(
        place,
        json!({
            "area": { "id": "area7", "name": "Ала-Арча" },
            "timezone": "Asia/Bishkek",
            "grid": { "cols": 235, "rows": 235, "cell_m": 30 },
            "station": {
                "id": "hut", "name": "Хижина Рацека", "lat": 42.53494, "lon": 74.528937,
                "elevation_m": 3370.0, "row": 51, "col": 59,
            },
        })
    );
    let answer = map.request("GET", PLACE);
    assert_eq!(answer.headers["content-type"], "application/json");
    assert_eq!(answer.headers["cache-control"], "no-cache");
    let known = format!("If-None-Match: {}\r\n", answer.headers["etag"]);
    let again = map.request_with("GET", PLACE, &known);
    assert_eq!((again.code, again.bytes.len()), (304, 0));
    assert_eq!(map.refusal("POST", PLACE).0, 405);
    assert_eq!(told(&map.request("GET", "/").body), answer.body);
    assert!(!map.log().contains("background"), "{}", map.log());
}

#[test]
fn page_of_another_area_has_its_names() {
    let mut map = Map::start("place-names");
    another_place(&map);
    map.restart();
    let place = place_of(&map);
    assert_eq!(place["area"]["name"], "Валь & <b>Д’Эрен");
    assert_eq!(place["timezone"], "Europe/Zurich");
    assert_eq!(place["station"]["elevation_m"], 2928.4);
    let html = map.request("GET", "/").body;
    for text in [
        "<title>Валь &amp; &lt;b>Д’Эрен · прогноз</title>",
        "<h1>Валь &amp; &lt;b>Д’Эрен</h1>",
        "часовой пояс Europe/Zurich",
    ] {
        assert!(html.contains(text), "{text}");
    }
    // The name of the station does not end the element, and the program reads it as it was.
    assert_eq!(serde_json::from_str::<Value>(told(&html)).unwrap(), place);
    for text in ["Ала-Арч", "Рацек", "Бишкек", "Bishkek", "{area}", "{place}"] {
        assert!(!html.contains(text), "{text}");
    }
}

#[test]
fn background_of_the_settings_has_addresses_of_its_own() {
    let mut map = Map::start("place-background");
    let usual = address(&map);
    let dir = map.edge.dir.join("maps");
    copy_background(&dir, |base| {
        base["points"] = json!([["peak", "Другая", null, 10, 20]]);
    });
    set_background(&map, &dir);
    map.restart();
    assert!(!map.log().contains("background"), "{}", map.log());
    let own = address(&map);
    assert_ne!(own, usual);
    let path = format!("/assets/{own}/base.json");
    map.check_forms(&path);
    let answer = map.request("GET", &path);
    assert_eq!(answer.bytes, fs::read(dir.join("base.json")).unwrap());
    assert!(answer.headers["cache-control"].contains("immutable"));
    // Whoever has kept the built-in one does not get it mixed with this.
    let old = format!("/assets/{usual}/base.json");
    assert_eq!(map.refusal("GET", &old).0, 404);
}

/// The forecast does not depend on the background, and nothing is moved silently.
#[test]
fn unsuitable_background_leaves_only_the_station() {
    let mut map = Map::start("place-blank");
    assert!(map.edge.import(complete()).status.success());
    let dir = map.edge.dir.join("maps");
    set_background(&map, &dir);
    let mut check = |reason: &str| {
        map.restart();
        let log = map.log();
        assert!(log.contains("there is no background"), "{reason}: {log}");
        assert!(log.contains(reason), "{reason}: {log}");
        let base = base_of(&map);
        assert_eq!(
            (&base["blank"], &base["layers"]),
            (&json!(true), &json!({}))
        );
        assert_eq!(base["area"], json!([0, 0, 7050]));
        let station = json!([["hut", "Хижина Рацека", "3370", 1785, 5505]]);
        assert_eq!(base["points"], station);
        assert_eq!(map.refusal("GET", "/assets/relief.jpg").0, 404);
        assert!(!map.request("GET", "/").body.contains("relief.jpg"));
        assert_eq!(map.request("GET", "/map/v1/status").code, 200);
        assert_eq!(map.request("GET", "/map/v1/releases/1").code, 200);
    };
    check("base.json");
    type Change = fn(&mut Value);
    let wrong: [(&str, Change); 11] = [
        ("is made for EPSG:32644", |base| {
            base["epsg"] = json!(32_644)
        }),
        ("invalid type", |base| base["epsg"] = json!("32643")),
        ("is made for the area", |base| {
            base["origin"][0] = json!(454_230)
        }),
        ("is made for the area", |base| {
            base["origin"][1] = json!(4_699_199)
        }),
        ("is made for the area", |base| base["area"][2] = json!(5010)),
        ("is not inside", |base| base["area"][0] = json!(8000)),
        ("size must be", |base| base["size"][0] = json!(0)),
        ("another shape", |base| base["size"][0] = json!(14_500)),
        ("wrong shape", |base| {
            base["layers"]["path"] = json!([[1, 2, 3]])
        }),
        ("wrong shape", |base| {
            base["layers"]["ice"] = json!([[1, 2, 3, 4]])
        }),
        ("unknown variant", |base| {
            base["layers"]["rocks"] = json!([])
        }),
    ];
    for (reason, change) in wrong {
        copy_background(&dir, change);
        check(reason);
    }
    // One that does not say where it lies, as all did before.
    copy_background(&dir, |base| {
        base.as_object_mut().unwrap().remove("origin");
    });
    check("missing field `origin`");
    copy_background(&dir, |_| {});
    fs::write(dir.join("relief.jpg"), b"<html>").unwrap();
    check("relief.jpg: the frame is not a JPEG");
    fs::write(dir.join("relief.jpg"), vec![0; (1 << 20) + 1]).unwrap();
    check("relief.jpg: is larger than 1 MiB");
    fs::remove_file(dir.join("relief.jpg")).unwrap();
    let pipe = Command::new("mkfifo").arg(dir.join("relief.jpg")).status();
    assert!(pipe.unwrap().success());
    check("relief.jpg: is not a file");
}

/// The same metres in the next zone are 490 km away.
#[test]
fn node_of_another_zone_shows_nothing_of_this_one() {
    let mut map = Map::start("place-zone");
    assert!(map.edge.import(complete()).status.success());
    map.edit("project", "EPSG:32643", "EPSG:32644");
    map.edit("project", "lon: 74.528937", "lon: 80.528937");
    map.restart();
    let foreign = (503, "release_foreign".to_owned());
    assert_eq!(map.refusal("GET", "/map/v1/status"), foreign);
    let reason =
        "the built-in one: base.json: is made for EPSG:32643, the settings have EPSG:32644";
    assert!(map.log().contains(reason), "{}", map.log());
    assert_eq!(base_of(&map)["blank"], true);
    let place = place_of(&map);
    assert_eq!(
        (&place["station"]["row"], &place["station"]["col"]),
        (&json!(51), &json!(59))
    );
    // Its state belongs to the other grid, so nothing more is taken into it.
    let refused = map.edge.import(complete());
    assert!(!refused.status.success());
    let reason = String::from_utf8(refused.stderr).unwrap();
    assert!(reason.contains("grid"), "{reason}");

    let dir = map.edge.dir.join("maps");
    copy_background(&dir, |base| base["epsg"] = json!(32_644));
    set_background(&map, &dir);
    map.restart();
    assert!(!map.log().contains("background"), "{}", map.log());
}

#[test]
fn built_in_background_is_not_shown_under_another_area() {
    let mut map = Map::start("place-moved");
    map.edit("project", "west: 459531", "west: 459831");
    map.edit("project", "north: 4710825", "north: 4710525");
    map.restart();
    assert!(
        map.log()
            .contains("the built-in one: base.json: is made for the area")
    );
    let place = place_of(&map);
    assert_eq!(
        (&place["station"]["row"], &place["station"]["col"]),
        (&json!(41), &json!(49))
    );
    assert_eq!(base_of(&map)["blank"], true);

    let dir = map.edge.dir.join("maps");
    copy_background(&dir, |base| base["origin"] = json!([454_500, 4_698_900]));
    set_background(&map, &dir);
    map.restart();
    assert!(!map.log().contains("background"), "{}", map.log());
    assert_eq!(map.request("GET", "/assets/relief.jpg").code, 200);
}

//! The last frame of the camera on the map, and when nobody may see it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fs;

use ala::domain::Sha256Digest;
use serde_json::{Value, json};

use common::map::{Map, frame, keep_frame, schema, show_frames};

const CAMERA: &str = "/map/v1/camera";
const TIME: &str = "2026-01-01T00:00:00Z";

fn status(map: &Map) -> Value {
    let answer = map.request("GET", CAMERA);
    assert_eq!(answer.code, 200, "{}", answer.body);
    assert_eq!(answer.headers["cache-control"], "no-store");
    let status: Value = serde_json::from_str(&answer.body).unwrap();
    let rules = schema("CameraStatus");
    assert_eq!(names(&status), names(&rules["properties"]));
    if !status["frame"].is_null() {
        let rules = &rules["properties"]["frame"]["oneOf"][0]["properties"];
        assert_eq!(names(&status["frame"]), names(rules));
    }
    status
}

fn names(object: &Value) -> BTreeSet<&String> {
    object.as_object().unwrap().keys().collect()
}

fn address(name: &str) -> String {
    format!("{CAMERA}/{}", Sha256Digest::of(&frame(name)))
}

#[test]
fn frames_are_not_shown_until_it_is_allowed() {
    let mut map = Map::start("camera-private");
    keep_frame(&map, TIME, "day");
    let hidden = |map: &Map| {
        let status = status(map);
        assert_eq!(
            (&status["enabled"], &status["frame"]),
            (&json!(false), &Value::Null)
        );
        let refusal = map.refusal("GET", &address("day"));
        assert_eq!(refusal, (404, "not_found".to_owned()));
    };
    hidden(&map);
    // To take them for the hut itself is not yet to show them.
    show_frames(&mut map);
    map.edit("edge", "frames_public: true", "frames_public: false");
    map.restart();
    hidden(&map);
}

#[test]
fn only_the_last_frame_is_shown_and_not_for_long() {
    let mut map = Map::start("camera-public");
    show_frames(&mut map);
    assert_eq!(status(&map)["frame"], Value::Null);
    keep_frame(&map, TIME, "day");
    let shown = status(&map);
    assert_eq!(shown["enabled"], true);
    let expected = json!({
        "captured_at": TIME, "sha256": Sha256Digest::of(&frame("day")).to_string(),
        "width": 64, "height": 48, "is_night": false, "ttl_s": 6 * 3600,
    });
    assert_eq!(shown["frame"], expected);
    let picture = map.request("GET", &address("day"));
    assert_eq!((picture.code, &picture.bytes), (200, &frame("day")));
    assert_eq!(picture.headers["content-type"], "image/jpeg");
    assert_eq!(picture.headers["cache-control"], "no-cache");
    let known = format!("If-None-Match: {}\r\n", picture.headers["etag"]);
    assert_eq!(map.request_with("GET", &address("day"), &known).code, 304);
    assert_eq!(map.refusal("POST", CAMERA).0, 405);
    assert_eq!(map.refusal("GET", &format!("{CAMERA}/frame.json")).0, 400);

    // The one before is still on the disk, but it is not the last.
    keep_frame(&map, "2026-01-01T00:01:00Z", "night");
    assert_eq!(status(&map)["frame"]["is_night"], true);
    assert_eq!(map.refusal("GET", &address("day")).0, 404);
    assert_eq!(map.request("GET", &address("night")).code, 200);

    map.advance(6 * 3600);
    assert_eq!(status(&map)["frame"], Value::Null);
    assert_eq!(map.refusal("GET", &address("night")).0, 404);
    // Nor one that a wrong clock has marked with a time to come.
    keep_frame(&map, "2026-01-01T09:00:00Z", "night");
    assert_eq!(status(&map)["frame"], Value::Null);
}

#[test]
fn damaged_frame_is_not_shown() {
    let mut map = Map::start("camera-damaged");
    show_frames(&mut map);
    keep_frame(&map, TIME, "day");
    let dir = map.edge.root().join("camera");
    let file = dir.join(format!("{}.jpg", Sha256Digest::of(&frame("day"))));
    fs::write(&file, frame("night")).unwrap();
    let damaged = (503, "frame_damaged".to_owned());
    for _ in 0..3 {
        assert_eq!(map.refusal("GET", &address("day")), damaged);
    }
    assert_eq!(map.log().matches("does not fit").count(), 1);
    fs::remove_file(file).unwrap();
    assert_eq!(map.refusal("GET", &address("day")).0, 404);
    fs::write(dir.join("frame.json"), "{").unwrap();
    assert_eq!(map.refusal("GET", CAMERA), damaged);
    // The forecast has nothing to do with it.
    assert_eq!(map.request("GET", "/map/v1/status").code, 200);
}

#[test]
fn age_of_a_frame_is_not_told_by_a_wrong_clock() {
    let mut map = Map::start("camera-clock");
    show_frames(&mut map);
    keep_frame(&map, TIME, "day");
    assert!(status(&map)["frame"].is_object());
    map.set_clock_back(7200);
    let told = status(&map);
    assert_eq!((&told["now"], &told["frame"]), (&Value::Null, &Value::Null));
    assert_eq!(told["enabled"], true);
    let refusal = map.refusal("GET", &address("day"));
    assert_eq!(refusal, (503, "clock_unknown".to_owned()));
}

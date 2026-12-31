use std::path::PathBuf;

use super::*;

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-scenes-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> Scenes {
        Scenes::open(&self.0, Mode::Shadow).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(text: &str) -> UtcInstant {
    format!("2026-12-{text}Z").parse().unwrap()
}

fn hour(text: &str) -> UtcHour {
    UtcHour::floor(at(&format!("{text}:00:00")).second())
}

fn since() -> UtcSecond {
    at("01T00:00:00").second()
}

/// Picture of a day at 06 UTC, made at 08 UTC and received at the given time.
fn scene(day: &str, contents: &str, time: &str) -> Scene {
    Scene {
        tile: "MGRS-43TDH".to_owned(),
        datatake: format!("GS2B_202612{day}"),
        strip: Some("S1".to_owned()),
        id: format!("S2B_{day}_0"),
        platform: "sentinel-2b".to_owned(),
        baseline: "05.13".to_owned(),
        acquired_at: at(&format!("{day}T06:00:00.5")),
        generated_at: at(&format!("{day}T08:00:00")),
        updated_at: at(&format!("{day}T09:00:00")),
        uri: "https://example.org/SCL.tif".to_owned(),
        etag: None,
        frame: Frame::default(),
        parser: "scl-1".to_owned(),
        first_seen: at(time),
        received_at: at(time),
        decoded_at: at(time),
        sha256: Sha256Digest::of(contents.as_bytes()),
        rejection: None,
    }
}

fn admit(scenes: &mut Scenes, scene: &Scene) -> Admission {
    let now = scene.decoded_at;
    scenes.admit(Origin::Live, scene, || Some(now)).unwrap()
}

fn known(scenes: &Scenes, cutoff: &str) -> Vec<Scene> {
    let found = scenes.known_at(hour(cutoff), since()).unwrap();
    found.into_iter().map(|one| one.scene).collect()
}

#[test]
fn picture_is_known_only_after_it_was_ready() {
    let root = Root::new("ready");
    let mut scenes = root.open();
    let one = scene("20", "a", "20T11:00:00.001");
    assert_eq!(admit(&mut scenes, &one), Admission::New(1));
    assert!(matches!(
        scenes.known_at(hour("20T11"), since()),
        Err(SceneError::CutoffOpen(_))
    ));
    scenes.close(hour("20T12")).unwrap();
    // Taken five hours before, but it was not here yet.
    assert!(known(&scenes, "20T11").is_empty());
    assert_eq!(known(&scenes, "20T12"), [one]);

    // The clock says that it came before the closed cutoff, the answer stays the same.
    let late = scene("19", "b", "20T11:30:00");
    assert_eq!(admit(&mut scenes, &late), Admission::New(1));
    assert_eq!(known(&scenes, "20T12").len(), 1);
    scenes.close(hour("20T13")).unwrap();
    let days: Vec<_> = known(&scenes, "20T13")
        .into_iter()
        .map(|one| one.id)
        .collect();
    assert_eq!(days, ["S2B_19_0", "S2B_20_0"]);
    let from = at("20T00:00:00").second();
    assert_eq!(scenes.known_at(hour("20T13"), from).unwrap().len(), 1);
}

#[test]
fn last_version_is_taken_before_its_quality() {
    let root = Root::new("versions");
    let mut scenes = root.open();
    let first = scene("20", "a", "20T11:00:00");
    let mut second = Scene {
        id: "S2B_20_1".to_owned(),
        generated_at: at("22T00:00:00"),
        ..scene("20", "b", "22T01:00:00")
    };
    second.rejection = Some("damaged".to_owned());
    admit(&mut scenes, &first);
    assert_eq!(admit(&mut scenes, &second), Admission::New(2));
    // Neither a repeat nor another old version brings the first one back.
    let again = scene("20", "a", "22T02:00:00");
    assert_eq!(admit(&mut scenes, &again), Admission::Repeated(1));
    let old = Scene {
        id: "S2B_20_2".to_owned(),
        generated_at: at("21T00:00:00"),
        ..scene("20", "c", "22T03:00:00")
    };
    assert_eq!(admit(&mut scenes, &old), Admission::New(3));
    drop(scenes);

    let scenes = root.open();
    scenes.close(hour("23T00")).unwrap();
    assert_eq!(known(&scenes, "23T00"), [second.clone()]);
    assert_eq!(known(&scenes, "21T00"), [first]);
    let latest = scenes.latest(since()).unwrap();
    assert_eq!((latest.len(), &latest[0].scene), (1, &second));
    assert_eq!(scenes.loaded(since()).unwrap().len(), 3);
}

#[test]
fn strip_made_later_does_not_replace_another_one() {
    let root = Root::new("strips");
    let mut scenes = root.open();
    let first = scene("20", "a", "20T11:00:00");
    let mut second = Scene {
        id: "S2B_20_1".to_owned(),
        strip: Some("S2".to_owned()),
        generated_at: at("20T09:00:00"),
        ..scene("20", "b", "20T12:00:00")
    };
    second.rejection = Some("damaged".to_owned());
    admit(&mut scenes, &first);
    assert_eq!(admit(&mut scenes, &second), Admission::New(1));
    scenes.close(hour("21T00")).unwrap();
    assert_eq!(known(&scenes, "21T00"), [first, second]);
}

#[test]
fn record_without_a_strip_is_still_read() {
    let old = Scene {
        strip: None,
        ..scene("20", "a", "20T11:00:00")
    };
    let text = serde_json::to_string(&old).unwrap();
    assert!(!text.contains("strip"));
    assert_eq!(serde_json::from_str::<Scene>(&text).unwrap(), old);
    assert_eq!(old.identity().1, "GS2B_20261220");
}

#[test]
fn wrong_scenes_are_refused() {
    let root = Root::new("wrong");
    let mut scenes = root.open();
    let now = at("20T12:00:00");
    let good = scene("20", "a", "20T11:00:00");
    let future = Scene {
        acquired_at: at("20T11:30:00"),
        ..good.clone()
    };
    let nameless = Scene {
        datatake: String::new(),
        ..good.clone()
    };
    let early = Scene {
        decoded_at: at("20T10:59:59"),
        ..good.clone()
    };
    for wrong in [future, nameless, early] {
        let refused = scenes.admit(Origin::Live, &wrong, || Some(now));
        assert!(matches!(refused, Err(SceneError::Scene(_))));
    }
    let refused = scenes.admit(Origin::Demo, &good, || Some(now));
    assert!(matches!(refused, Err(SceneError::WrongOrigin(..))));
    let refused = scenes.admit(Origin::Live, &good, || None);
    assert!(matches!(refused, Err(SceneError::Clock)));
    assert!(scenes.loaded(since()).unwrap().is_empty());
}

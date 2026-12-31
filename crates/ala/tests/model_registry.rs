// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use ala::core::stations::{FACTS, Trained, Wanted};
use ala::domain::Sha256Digest;
use ala::store::{ModelError, Models};

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-models-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join("models").join(name)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wanted() -> Wanted<'static> {
    Wanted {
        variant: "trio/nearest/k65",
        station: "hut",
        station_version: Sha256Digest::of(b"place"),
    }
}

fn model(rows: &[u8]) -> Trained {
    let wanted = wanted();
    Trained {
        facts: FACTS.map(str::to_owned).to_vec(),
        facts_version: 1,
        variant: wanted.variant.to_owned(),
        station: wanted.station.to_owned(),
        station_version: wanted.station_version,
        from: "2026-11-01T00:00:00Z".parse().unwrap(),
        until: "2026-12-01T00:00:00Z".parse().unwrap(),
        rows_sha256: Sha256Digest::of(rows),
        program: "valley 0.1.0".to_owned(),
        lines: BTreeMap::new(),
        controls: BTreeMap::new(),
    }
}

#[test]
fn model_in_force_is_only_the_chosen_one() {
    let root = Root::new("choice");
    let models = Models::at(&root.0);
    assert!(models.in_force(wanted()).unwrap().is_none());
    assert!(matches!(models.go_back(), Err(ModelError::NothingChosen)));
    assert!(!root.file("").exists());

    let (first, second) = (model(b"first"), model(b"second"));
    let one = models.keep(&first).unwrap();
    // To keep is not to choose.
    assert!(models.in_force(wanted()).unwrap().is_none());
    assert_eq!(models.keep(&first).unwrap(), one);
    let two = models.keep(&second).unwrap();
    assert_ne!(one, two);
    for digest in [one, two, two] {
        models.choose(digest, wanted()).unwrap();
    }
    let models = Models::at(&root.0);
    assert_eq!(models.in_force(wanted()).unwrap(), Some((two, second)));
    // Choosing twice has not made a step that leads back to the same.
    assert_eq!(models.go_back().unwrap(), Some(one));
    assert_eq!(models.in_force(wanted()).unwrap(), Some((one, first)));
    assert_eq!(models.go_back().unwrap(), None);
    assert!(models.in_force(wanted()).unwrap().is_none());
    assert!(matches!(models.go_back(), Err(ModelError::NothingChosen)));
    // The files stay.
    assert!(models.read(one).is_ok() && models.read(two).is_ok());
}

#[test]
fn incompatible_model_is_neither_chosen_nor_replaced() {
    let root = Root::new("schema");
    let models = Models::at(&root.0);
    let good = models.keep(&model(b"good")).unwrap();
    models.choose(good, wanted()).unwrap();
    let mut other = model(b"other");
    other.facts_version = 2;
    let other = models.keep(&other).unwrap();
    let refused = models.choose(other, wanted()).unwrap_err();
    assert!(matches!(refused, ModelError::Incompatible(_)), "{refused}");
    assert_eq!(models.in_force(wanted()).unwrap().unwrap().0, good);

    // The station was moved after the choice.
    let moved = Wanted {
        station_version: Sha256Digest::of(b"moved"),
        ..wanted()
    };
    let refused = models.in_force(moved).unwrap_err();
    assert!(matches!(refused, ModelError::Incompatible(_)), "{refused}");
    let unknown = Sha256Digest::of(b"nobody");
    let refused = models.choose(unknown, wanted()).unwrap_err();
    assert!(matches!(refused, ModelError::Unknown(one) if one == unknown));
}

#[test]
fn damaged_or_later_files_are_refused() {
    let root = Root::new("damage");
    let models = Models::at(&root.0);
    let one = models.keep(&model(b"one")).unwrap();
    let two = models.keep(&model(b"two")).unwrap();
    models.choose(one, wanted()).unwrap();
    models.choose(two, wanted()).unwrap();
    let path = root.file(&format!("{two}.json"));
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("hut", "hat")).unwrap();
    let reason = || models.in_force(wanted()).unwrap_err().to_string();
    // The one before does not step in by itself.
    assert!(
        reason().contains("not the model of its name"),
        "{}",
        reason()
    );

    // A later program has another version, and its file is whole.
    let text = text.replacen("\"version\": 1", "\"version\": 2", 1);
    let later = Sha256Digest::of(text.as_bytes());
    fs::write(root.file(&format!("{later}.json")), &text).unwrap();
    let refused = models.choose(later, wanted()).unwrap_err().to_string();
    assert!(refused.contains("version is not known"), "{refused}");

    fs::write(root.file("chosen.json"), r#"{"version":2,"models":[]}"#).unwrap();
    assert!(reason().contains("version is not known"), "{}", reason());
    fs::write(root.file("chosen.json"), "{").unwrap();
    assert!(models.go_back().is_err());
}

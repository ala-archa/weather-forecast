//! Both nodes go to another area and back, over the state that the real programs of the
//! earlier area have left. These come from the last commit before the change, unpatched and
//! with the settings of that commit.

use super::*;

/// The names are any, nothing in the programs knows them.
const EARLIER: &str = "some-trial-7";
const LATER: &str = "some-wider-2";
const EARLIER_RELEASES: [&str; 2] = ["edge/releases", "valley/outbox/releases"];
const LATER_HUT: &str = "edge/channels/some-wider-2";
const LATER_VALLEY: &str = "valley/channels/some-wider-2/outbox";
/// What goes on over both streams.
const SHARED: [&str; 5] = [
    "edge/journal/journal.db",
    "valley/catalog/catalog.db",
    "valley/events/events.db",
    "valley/forecasts/forecasts.db",
    "valley/observations/observations.db",
];

impl Stand {
    /// A stand with the settings of both areas, every node takes one of them.
    fn of_two_areas(name: &str) -> Self {
        let stand = Stand::with_models(name);
        stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
        experiments(&stand, true);
        let later = stand.dir.join("config");
        let earlier = stand.dir.join("config-earlier");
        fs::create_dir(&earlier).unwrap();
        for entry in fs::read_dir(&later).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let own = programs("earlier").join("config").join(&name);
            let mut text = fs::read_to_string(own).unwrap();
            for (old, new) in [
                ("root: ../var/lab", "root: ../state"),
                ("../doc/", &*format!("{REPOSITORY}/doc/")),
                ("rate_bps: 800000", "rate_bps: 80000000"),
                ("rtt_ms: 300", "rtt_ms: 4"),
                ("fail_after_blocks: 7", "fail_after_blocks: 1000000"),
                ("poll_seconds: 120", "poll_seconds: 1"),
                ("max_backoff_s: 300", "max_backoff_s: 2"),
                ("poll_s: 120", "poll_s: 1"),
                ("mode: \"off\"", "mode: shadow"),
                ("stream: demo-compact-v1", &*format!("stream: {EARLIER}")),
            ] {
                text = text.replace(old, new);
            }
            assert!(!text.contains("235"), "{name}");
            fs::write(earlier.join(name), text).unwrap();
        }
        stand.configure(
            "lab",
            &[(
                "stream: demo-area7-v1\n",
                &format!("stream: {LATER}\nstate_stream: {EARLIER}\n"),
            )],
        );
        stand
    }

    /// Starts both nodes, each of the earlier area or of the later one.
    fn up_of_areas(&self, valley: &str, edge: &str) {
        let bin = self.dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        copy_program(Path::new(LAB), &bin.join("weather-forecast-lab"));
        for (node, build) in [("valley", valley), ("edge", edge)] {
            let program = program_from(build, node);
            let config = self.dir.join("config");
            let config = config.display();
            // The stand gives every node the settings of the later area.
            let turn = if build == "earlier" {
                format!(
                    "for one; do shift\ncase $one in '{config}/'*) \
                     one='{config}-earlier/'${{one##*/}};; esac\nset -- \"$@\" \"$one\"\ndone\n"
                )
            } else {
                String::new()
            };
            let script = format!("#!/bin/sh\n{turn}exec '{}' \"$@\"\n", program.display());
            let draft = self.dir.join("script");
            fs::write(&draft, script).unwrap();
            let _ = fs::remove_file(bin.join(format!("weather-forecast-{node}")));
            copy_program(&draft, &bin.join(format!("weather-forecast-{node}")));
        }
        self.up();
        for (node, command, build) in [
            ("valley", "run", valley),
            ("edge", "run", edge),
            ("edge", "map", edge),
        ] {
            let process = self.process(node, command);
            let program = fs::read_link(format!("/proc/{process}/exe")).unwrap();
            let wanted = fs::canonicalize(program_from(build, node)).unwrap();
            assert_eq!(program, wanted, "{node} {command}");
        }
    }

    /// Releases and numbers that one node keeps of a stream, byte by byte.
    fn channel(&self, node: &str, stream: &str) -> BTreeMap<PathBuf, Sha256Digest> {
        let places = match (node, stream) {
            ("edge", EARLIER) => vec![
                "edge/state.db",
                "edge/state.db-wal",
                "edge/pending",
                "edge/releases",
            ],
            ("valley", EARLIER) => vec!["valley/outbox"],
            ("edge", _) => vec![LATER_HUT],
            _ => vec![LATER_VALLEY],
        };
        let found = places.into_iter().flat_map(|one| files(&self.state(one)));
        found
            .filter(|(path, _)| !path.to_string_lossy().ends_with("-shm"))
            .collect()
    }

    fn channels(&self, stream: &str) -> [BTreeMap<PathBuf, Sha256Digest>; 2] {
        ["edge", "valley"].map(|node| self.channel(node, stream))
    }

    /// Number in force and the highest one of a stream at the hut, the last one of the valley.
    fn numbers_of(&self, stream: &str) -> [i64; 3] {
        let (hut, valley) = match stream {
            EARLIER => ("edge".to_owned(), "valley/outbox".to_owned()),
            _ => (LATER_HUT.to_owned(), LATER_VALLEY.to_owned()),
        };
        let hut = format!("{hut}/state.db");
        [
            self.ask(&hut, "SELECT active FROM state").unwrap(),
            self.ask(&hut, "SELECT high_water FROM state").unwrap(),
            self.ask(
                &format!("{valley}/state.db"),
                "SELECT high_water FROM state",
            )
            .unwrap(),
        ]
    }

    /// An hour passes, the valley issues its release and the candidates.
    fn hour(&self, seq: u64, hour: &str) {
        self.advance(1);
        self.wait_for(&format!("release {seq} from {hour}"));
        self.wait_for(&format!("candidates of the temperature for {hour}"));
    }

    /// The valley has found another stream at the hut since its last start.
    fn is_refused(&self, stream: &str) {
        let line = format!("delivery is delayed: the node expects stream {stream}");
        wait_until(&line, || {
            let log = self.log("valley");
            let start = log.rfind("valley: started at").unwrap();
            log[start..].contains(&line)
        });
    }

    /// A manifest and a block that were on their way when the hut has changed its stream.
    fn refuses_late(&self, manifest: &[u8], seq: u64) {
        let other = self.channel("edge", EARLIER);
        let own = self.channel("edge", LATER);
        // A number that only the stream can speak against.
        let mut manifest: serde_json::Value = serde_json::from_slice(manifest).unwrap();
        manifest["seq"] = seq.into();
        let path = format!("/sync/v1/releases/{seq}");
        let (code, answer) = private_call(
            self,
            &format!("PUT {path}"),
            manifest.to_string().as_bytes(),
        );
        assert!((400..500).contains(&code), "{code} {answer}");
        let block = b"a block of the other stream";
        let request = format!(
            "PUT {path}/objects/h000/blocks/0 HTTP/1.1\r\nX-Block-SHA256: {}\r\nX-Rest:",
            Sha256Digest::of(block)
        );
        let (code, answer) = private_call(self, &request, block);
        assert!((400..500).contains(&code), "{code} {answer}");
        let (code, answer) = private_call(self, &format!("POST {path}/commit"), b"");
        assert!((400..500).contains(&code), "{code} {answer}");
        assert!(self.channel("edge", EARLIER) == other, "the earlier stream");
        assert!(self.channel("edge", LATER) == own, "the later stream");
    }

    /// Everything the hut has measured until now is at the valley.
    fn hands_over(&self) {
        let last = self.ask(SHARED[0], "SELECT last FROM journal").unwrap();
        wait_until("the observations arrive", || {
            self.ask(SHARED[4], "SELECT max(through) FROM epochs") >= Some(last)
        });
    }

    /// Cells in a row of the release that the map shows.
    fn side(&self) -> u64 {
        let seq = self.status().1.unwrap();
        let manifest = self.fetch(&format!("/map/v1/releases/{seq}"));
        manifest["grid"]["cols"].as_u64().unwrap()
    }
}

/// Stopped stand, both nodes of which have worked with the earlier area. The hut has two
/// releases, the third one is only at the valley.
fn worked_with_the_earlier_area(name: &str) -> Stand {
    let stand = Stand::of_two_areas(name);
    stand.up_of_areas("earlier", "earlier");
    stand.wait_for(FIRST_RUN);
    for (seq, hour) in [(1, "2026-01-01T01"), (2, "2026-01-01T02")] {
        stand.hour(seq, hour);
        wait_for_active(&stand, seq);
    }
    stand.link("down");
    stand.hour(3, "2026-01-01T03");
    stand.down();
    stand.link("up");
    assert_eq!(stand.numbers_of(EARLIER), [2, 2, 3]);
    stand
}

#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn another_area_begins_beside_the_earlier_one() {
    let stand = worked_with_the_earlier_area("areas");
    let mut shared = stand.read_of(&SHARED);
    let mut goes_on = |what: &str| {
        let now = stand.read_of(&SHARED);
        now.keeps_rows(&shared, what);
        assert_eq!(now.versions, shared.versions, "{what}");
        let epoch = |state: &State| state.word(SHARED[0], "journal", 1).to_owned();
        assert_eq!(epoch(&now), epoch(&shared), "{what}");
        for column in [2, 3] {
            let of = |state: &State| state.number(SHARED[0], "journal", column);
            assert!(of(&now) >= of(&shared), "{what}");
        }
        shared = now;
    };
    let manifest_of = |path: &str| fs::read(stand.state(path).join("manifest.json")).unwrap();
    let of_earlier = manifest_of("valley/outbox/releases/3");

    // Wrong names stop both nodes, nothing is begun anew.
    let before = files(&stand.state("edge"));
    let before_valley = stand.channel("valley", EARLIER);
    for wrong in ["", "state_stream: some-trial-6\n"] {
        let right = format!("state_stream: {EARLIER}\n");
        stand.configure("lab", &[(&right, wrong)]);
        for node in ["valley", "edge"] {
            let config = stand.dir.join("config");
            let output = Command::new("timeout")
                .arg("20")
                .arg(programs("new").join(node))
                .args(["run", "--lab"])
                .args(
                    ["lab", "project", node]
                        .map(|name| config.join(format!("weather-forecast-{name}.yaml"))),
                )
                .output()
                .unwrap();
            assert!(!output.status.success(), "{node}: {}", text(&output));
            assert!(
                text(&output).contains("belongs to ") && text(&output).contains(EARLIER),
                "{node}: {}",
                text(&output)
            );
        }
        let line = format!("stream: {LATER}\n");
        stand.configure(
            "lab",
            &[(&format!("{line}{wrong}"), &format!("{line}{right}"))],
        );
    }
    assert!(files(&stand.state("edge")) == before);
    assert!(stand.channel("valley", EARLIER) == before_valley);
    assert!(!stand.state("valley/channels").exists());

    // Only the valley has the later area: the hut goes on showing what it has.
    // Its first release is that of the last closed hour, nobody has to wait for the next.
    stand.up_of_areas("new", "earlier");
    stand.wait_for("release 1 from 2026-01-01T03");
    stand.hour(2, "2026-01-01T04");
    stand.is_refused(EARLIER);
    assert_eq!((stand.status().1, stand.side()), (Some(2), 167));
    assert_eq!(stand.issued_at(LATER_VALLEY, 2)["grid"]["cols"], 235);
    stand.refuses_late(&manifest_of(&format!("{LATER_VALLEY}/releases/2")), 4);
    assert_eq!(stand.numbers_of(EARLIER), [2, 2, 3]);
    stand.down();
    goes_on("the valley is new");
    assert!(stand.channel("valley", EARLIER) == before_valley);
    let kept = stand.channels(EARLIER);

    // Then the hut. It has no forecast until the release arrives, and nothing is lost.
    stand.link("down");
    stand.up_of_areas("new", "new");
    assert_eq!(stand.status(), ("empty".to_owned(), None, 0, 0));
    stand.refuses_late(&of_earlier, 3);
    stand.link("up");
    wait_for_active(&stand, 2);
    assert_eq!(stand.side(), 235);
    stand.hands_over();
    // The releases of the later stream come and go, those of the earlier one stay.
    for (seq, hour) in [(3, "05"), (4, "06"), (5, "07"), (6, "08")] {
        stand.hour(seq, &format!("2026-01-01T{hour}"));
        wait_for_active(&stand, seq);
    }
    assert!(!stand.state(LATER_HUT).join("releases/2").exists());
    assert_eq!(stand.numbers_of(LATER), [6, 6, 6]);
    stand.down();
    goes_on("both are new");
    assert!(stand.channels(EARLIER) == kept);

    // The hut goes back alone and shows its own last release.
    let of_later = stand.channel("edge", LATER);
    stand.up_of_areas("new", "earlier");
    wait_until("the earlier release is shown", || {
        stand.status().1 == Some(2)
    });
    assert_eq!(stand.side(), 167);
    stand.is_refused(EARLIER);
    assert_eq!(stand.numbers_of(EARLIER), [2, 2, 3]);
    stand.down();
    assert!(stand.channel("edge", LATER) == of_later);
    assert!(stand.channel("valley", EARLIER) == kept[1]);
    goes_on("the hut is back");
    let of_later = stand.channels(LATER);

    // The valley goes back as well, and the earlier stream goes on with its next number.
    stand.up_of_areas("earlier", "earlier");
    stand.wait_for("release 4 from 2026-01-01T08");
    stand.hour(5, "2026-01-01T09");
    wait_for_active(&stand, 5);
    stand.hands_over();
    stand.down();
    assert_eq!(stand.numbers_of(EARLIER), [5, 5, 5]);
    assert!(stand.channels(LATER) == of_later);
    goes_on("both are back");
    for place in EARLIER_RELEASES {
        assert!(stand.state(place).join("5").is_dir(), "{place}");
    }

    // The hut is new again, the valley is not: the map has the last release of the wide area.
    let kept = stand.channels(EARLIER);
    stand.up_of_areas("earlier", "new");
    wait_until("the later release is shown", || stand.status().1 == Some(6));
    assert_eq!(stand.side(), 235);
    stand.is_refused(LATER);
    stand.refuses_late(&manifest_of("valley/outbox/releases/5"), 7);
    stand.down();
    assert!(stand.channel("edge", EARLIER) == kept[0]);
    assert!(stand.channel("valley", LATER) == of_later[1]);
    let kept = stand.channels(EARLIER);

    // Both are new again: the next number of the later stream.
    stand.up_of_areas("new", "new");
    stand.wait_for("release 7 from 2026-01-01T09");
    stand.hour(8, "2026-01-01T10");
    wait_for_active(&stand, 8);
    stand.hands_over();
    stand.down();
    assert_eq!(stand.numbers_of(LATER), [8, 8, 8]);
    assert!(stand.channels(EARLIER) == kept);
    goes_on("both are new again");
}

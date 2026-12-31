#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

use super::*;

const LIMITS: Limits = Limits {
    all: 1000,
    nwp: 800,
    service: 100,
};
const START: i64 = 1_800_000_000;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-traffic-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn open(&self, seconds: i64) -> Traffic {
        Traffic::open(&self.0, LIMITS, at(seconds)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(seconds: i64) -> UtcInstant {
    UtcInstant::from_unix(START + seconds, 0).unwrap()
}

fn nwp(traffic: &mut Traffic, seconds: i64, bytes: u64) -> Result<Lease, TrafficError> {
    traffic.reserve(at(seconds), "gfs", Channel::Nwp, Purpose::Data, bytes)
}

fn left_when_exhausted(result: Result<Lease, TrafficError>) -> u64 {
    match result {
        Err(TrafficError::Exhausted { left, .. }) => left,
        other => panic!("{other:?}"),
    }
}

#[test]
fn reserves_and_charges_share_one_budget() {
    let dir = Dir::new("shared");
    let mut traffic = dir.open(0);
    let first = nwp(&mut traffic, 0, 400).unwrap();
    let _second = nwp(&mut traffic, 0, 300).unwrap();
    assert_eq!(left_when_exhausted(nwp(&mut traffic, 0, 1)), 0);
    // Indexes and repeats have a part of their own.
    let service = (Channel::Nwp, Purpose::Service);
    assert_eq!(traffic.left(at(0), service.0, service.1).unwrap(), 100);
    // Other sources see what the models have taken.
    let other = traffic.reserve(at(0), "isoc", Channel::Other, Purpose::Data, 301);
    assert_eq!(left_when_exhausted(other), 300);

    traffic.settle(&first, Some(at(5)), 150).unwrap();
    let usage = traffic.usage(at(5)).unwrap();
    assert_eq!(
        usage.nwp,
        Share {
            spent: 150,
            reserved: 300
        }
    );
    assert_eq!(usage.all, usage.nwp);
    assert_eq!(left_when_exhausted(nwp(&mut traffic, 5, 251)), 250);
    let settled_twice = traffic.settle(&first, Some(at(6)), 0);
    assert!(matches!(settled_twice, Err(TrafficError::NotOpen(_))));
}

#[test]
fn other_sources_are_limited_with_the_models() {
    let dir = Dir::new("other");
    let mut traffic = dir.open(0);
    let other = traffic
        .reserve(at(0), "isoc", Channel::Other, Purpose::Data, 600)
        .unwrap();
    traffic.settle(&other, Some(at(0)), 600).unwrap();
    assert_eq!(left_when_exhausted(nwp(&mut traffic, 0, 401)), 400);
    assert_eq!(traffic.usage(at(0)).unwrap().nwp, Share::default());
}

#[test]
fn window_slides() {
    let dir = Dir::new("window");
    let mut traffic = dir.open(0);
    for (seconds, bytes) in [(0, 500), (3600, 200)] {
        let lease = nwp(&mut traffic, seconds, bytes).unwrap();
        traffic.settle(&lease, Some(at(seconds)), bytes).unwrap();
    }
    assert_eq!(left_when_exhausted(nwp(&mut traffic, WINDOW_S - 1, 1)), 0);
    assert_eq!(left_when_exhausted(nwp(&mut traffic, WINDOW_S, 501)), 500);
    // A clock that was set back frees nothing.
    assert_eq!(traffic.usage(at(-1000)).unwrap().nwp.spent, 700);
}

#[test]
fn charge_counts_from_the_end_of_the_request() {
    let dir = Dir::new("late");
    let mut traffic = dir.open(0);
    let long = nwp(&mut traffic, 0, 700).unwrap();
    // A request that never ends does not leave the window.
    assert_eq!(traffic.usage(at(2 * WINDOW_S)).unwrap().nwp.reserved, 700);
    traffic.settle(&long, Some(at(600)), 700).unwrap();
    assert_eq!(traffic.usage(at(WINDOW_S + 599)).unwrap().nwp.spent, 700);
    assert_eq!(traffic.usage(at(WINDOW_S + 600)).unwrap().nwp.spent, 0);

    let unknown = nwp(&mut traffic, 2 * WINDOW_S, 10).unwrap();
    traffic.settle(&unknown, None, 10).unwrap();
    assert_eq!(traffic.usage(at(2 * WINDOW_S)).unwrap().nwp.spent, 10);
}

#[test]
fn crash_charges_the_whole_reserve() {
    let dir = Dir::new("crash");
    let mut traffic = dir.open(0);
    let done = nwp(&mut traffic, 0, 200).unwrap();
    traffic.settle(&done, Some(at(1)), 50).unwrap();
    let _unfinished = nwp(&mut traffic, 1, 300).unwrap();
    assert!(matches!(
        Traffic::open(&dir.0, LIMITS, at(2)),
        Err(TrafficError::Lock(LockError::Held(_)))
    ));
    drop(traffic);

    let traffic = dir.open(1000);
    let usage = traffic.usage(at(1000)).unwrap();
    assert_eq!(
        usage.nwp,
        Share {
            spent: 350,
            reserved: 0
        }
    );
    // Nobody knows when the last bytes came, so the day starts at the recovery.
    assert_eq!(traffic.usage(at(WINDOW_S + 999)).unwrap().nwp.spent, 300);
}

#[test]
fn refused_host_stays_refused() {
    let dir = Dir::new("refused");
    let mut traffic = dir.open(0);
    assert_eq!(traffic.refusal("data.test").unwrap(), None);
    traffic.refuse("data.test", 403, at(5)).unwrap();
    traffic.refuse("data.test", 401, at(9)).unwrap();
    drop(traffic);

    let mut traffic = dir.open(100);
    let refusal = traffic.refusal("data.test").unwrap().unwrap();
    assert_eq!((refusal.status, refusal.since), (403, at(5)));
    assert_eq!(traffic.refusal("mirror.test").unwrap(), None);
    assert!(traffic.allow("data.test").unwrap());
    assert!(!traffic.allow("data.test").unwrap());
    assert_eq!(traffic.refusal("data.test").unwrap(), None);
}

#[test]
fn limits_have_to_agree() {
    let dir = Dir::new("limits");
    for limits in [
        Limits {
            nwp: 1001,
            ..LIMITS
        },
        Limits {
            service: 800,
            ..LIMITS
        },
    ] {
        let opened = Traffic::open(&dir.0, limits, at(0));
        assert!(matches!(opened, Err(TrafficError::Limits)));
    }
}

#[test]
fn used_service_part_is_not_kept_twice() {
    let dir = Dir::new("service");
    let mut traffic = dir.open(0);
    let mut spend = |bytes| {
        let lease = traffic
            .reserve(at(0), "gfs", Channel::Nwp, Purpose::Service, bytes)
            .unwrap();
        traffic.settle(&lease, Some(at(0)), bytes).unwrap();
        traffic.left(at(0), Channel::Nwp, Purpose::Data).unwrap()
    };
    // 700 bytes of data still fit after 60 and 100 bytes of indexes, but not after more.
    assert_eq!([spend(60), spend(40), spend(50)], [700, 700, 650]);
}

#[test]
fn charge_that_could_not_be_written_is_not_lost() {
    let dir = Dir::new("unwritten");
    let mut traffic = dir.open(0);
    let lease = nwp(&mut traffic, 0, 400).unwrap();
    traffic
        .database
        .pragma_update(None, "query_only", true)
        .unwrap();
    assert!(traffic.settle(&lease, Some(at(0)), 100).is_err());
    assert!(nwp(&mut traffic, 0, 1).is_err());
    assert_eq!(traffic.usage(at(0)).unwrap().nwp.reserved, 400);
    traffic
        .database
        .pragma_update(None, "query_only", false)
        .unwrap();
    let _next = nwp(&mut traffic, 0, 600).unwrap();
    assert_eq!(
        traffic.usage(at(0)).unwrap().nwp,
        Share {
            spent: 100,
            reserved: 600
        }
    );
}

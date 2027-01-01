//! Runs inside of the isolated namespaces and owns both nodes.

use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ala::config::{EDGE_ADDRESS, EDGE_HOST, VALLEY_ADDRESS};
use ala::node::{READY, log};
use ala::store::{FileLock, LockError};

use crate::stand::{Stand, wait_ready};
use crate::tools::{self, HIDDEN_DIRS};
use lab::Outcome;

const NODE_TIMEOUT: Duration = Duration::from_secs(10);
const LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(100);
/// Any identifier except root works, files still belong to the developer.
const NODE_USER: &str = "1000";

/// The server that may be switched off while the rest of the stand goes on.
const VALLEY: &str = "valley";

/// Processes of the stand: the name of the log, the place, the program and its command.
const PROCESSES: [(&str, &str, &str, &str); 5] = [
    ("relay", "valley", "lab", "relay"),
    (VALLEY, "valley", "valley", "run"),
    ("station", "edge", "lab", "station"),
    ("edge", "edge", "edge", "run"),
    ("map", "edge", "edge", "map"),
];

struct Place {
    name: &'static str,
    address: String,
    peer: String,
    cpus: Vec<usize>,
    memory_mib: u32,
}

/// First process of the stand: when it ends, the kernel ends everything else.
pub fn supervise(config: &Path) -> Outcome<()> {
    let stand = Stand::open(config)?;
    let _lock = acquire(&stand.lock_file())?;
    remove_stop_request(&stand)?;

    let cpus = allowed_cpus(&fs::read_to_string("/proc/self/status")?)?;
    let (valley, edge) = (&stand.lab.valley, &stand.lab.edge);
    // Several stands at once must not crowd on the same processors.
    let first = RandomState::new().build_hasher().finish() as u32 % 1024;
    let (valley_address, edge_address) = (VALLEY_ADDRESS.to_string(), EDGE_ADDRESS.to_string());
    let places = [
        Place {
            name: "valley",
            address: valley_address.clone(),
            peer: edge_address.clone(),
            cpus: take_cpus(&cpus, first, valley.threads),
            memory_mib: valley.memory_mib,
        },
        Place {
            name: "edge",
            address: edge_address,
            peer: valley_address,
            cpus: take_cpus(&cpus, first + valley.threads, edge.threads),
            memory_mib: edge.memory_mib,
        },
    ];

    hide_host_services()?;
    connect(&places)?;
    let lab = std::env::current_exe()?;
    for place in &places {
        let mut probe = inside(place, &lab)?;
        // Any port will do, a refusal proves the connection as well.
        probe.arg("probe").arg(format!("{}:9", place.peer));
        tools::finish(&mut probe, "probe")
            .map_err(|error| format!("{} is not isolated: {error}", place.name))?;
    }

    let start = |name: &str| start_process(&stand, &places, &lab, name);
    let mut nodes = Vec::new();
    for (name, ..) in PROCESSES {
        if name != VALLEY || !stand.valley_off_file().try_exists()? {
            nodes.push((name, start(name)?));
        }
    }
    log("stand", "both nodes are running");
    writeln!(io::stdout(), "{READY}")?;
    let result = watch(&stand, &mut nodes, || start(VALLEY));
    // The same as a power loss for the nodes, their state has to survive it.
    for (_, child) in &mut nodes {
        child.kill()?;
        child.wait()?;
    }
    remove_stop_request(&stand)?;
    log("stand", "stopped");
    result
}

fn watch(
    stand: &Stand,
    nodes: &mut Vec<(&'static str, Child)>,
    start_valley: impl Fn() -> Outcome<Child>,
) -> Outcome<()> {
    let (stop, off) = (stand.stop_file(), stand.valley_off_file());
    loop {
        if stop.try_exists()? {
            return Ok(());
        }
        let valley = nodes.iter().position(|(name, _)| *name == VALLEY);
        match (valley, off.try_exists()?) {
            // The same as a power loss.
            (Some(valley), true) => {
                let (_, mut child) = nodes.remove(valley);
                child.kill()?;
                child.wait()?;
                log("stand", "the valley server is off");
            }
            (None, false) => {
                nodes.push((VALLEY, start_valley()?));
                log("stand", "the valley server is on");
            }
            _ => {}
        }
        for (name, child) in &mut *nodes {
            if let Some(status) = child.try_wait()? {
                return Err(format!("{name} ended unexpectedly, {status}").into());
            }
        }
        thread::sleep(POLL);
    }
}

/// A status request may hold the lock for a moment.
fn acquire(path: &Path) -> Outcome<FileLock> {
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match FileLock::acquire(path) {
            Err(LockError::Held(_)) if Instant::now() < deadline => thread::sleep(POLL),
            result => return Ok(result?),
        }
    }
}

fn remove_stop_request(stand: &Stand) -> Outcome<()> {
    match fs::remove_file(stand.stop_file()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// A network namespace does not cover sockets in the file system. Through them the
/// name service cache would resolve names outside, and Docker would run anything.
fn hide_host_services() -> Outcome<()> {
    // Resolved before the first directory disappears.
    let mount = tools::find("mount")?;
    let run = |args: &[&str]| tools::finish(Command::new(&mount).args(args), "mount");
    for dir in HIDDEN_DIRS {
        if !Path::new(dir).is_symlink() && Path::new(dir).is_dir() {
            run(&["-t", "tmpfs", "-o", "mode=755", "tmpfs", dir])?;
        }
    }
    // The valley server reaches the other node only through the relay.
    let hosts = "/run/hosts";
    fs::write(
        hosts,
        format!("127.0.0.1 localhost\n{VALLEY_ADDRESS} {EDGE_HOST}\n"),
    )?;
    run(&["--bind", hosts, "/etc/hosts"])
}

/// Gives every node its own network, the only way out leads to the other node.
fn connect(places: &[Place; 2]) -> Outcome<()> {
    let [valley, edge] = places;
    let ip = |args: &[&str]| tools::run("ip", args);
    for place in places {
        ip(&["netns", "add", place.name])?;
    }
    ip(&[
        "link",
        "add",
        "eth0",
        "netns",
        valley.name,
        "type",
        "veth",
        "peer",
        "name",
        "eth0",
        "netns",
        edge.name,
    ])?;
    for place in places {
        let address = format!("{}/30", place.address);
        ip(&["-n", place.name, "addr", "add", &address, "dev", "eth0"])?;
        for device in ["lo", "eth0"] {
            ip(&["-n", place.name, "link", "set", device, "up"])?;
        }
    }
    Ok(())
}

/// Runs a program in the network of a node, without privileges and environment.
fn inside(place: &Place, program: &Path) -> Outcome<Command> {
    let mut command = tools::command("nsenter")?;
    command
        .env_clear()
        .arg(format!("--net=/var/run/netns/{}", place.name))
        .arg("--")
        .arg(tools::find("unshare")?)
        .args(["--user", "--map-user", NODE_USER, "--map-group", NODE_USER])
        .arg("--")
        .arg(program);
    Ok(command)
}

/// Starts one of the processes of the stand and waits until it is ready.
fn start_process(stand: &Stand, places: &[Place], lab: &Path, wanted: &str) -> Outcome<Child> {
    let process = PROCESSES.iter().find(|(name, ..)| *name == wanted);
    let &(name, node, program, command) = process.ok_or("the process is not known")?;
    let place = places.iter().find(|place| place.name == node);
    let place = place.ok_or("the place is not known")?;
    let mut child = start_node(
        stand,
        place,
        &lab.with_file_name(format!("weather-forecast-{program}")),
        name,
        command,
    )?;
    wait_ready(&mut child, NODE_TIMEOUT)
        .map_err(|error| format!("{name} did not start, {error}, see its log"))?;
    Ok(child)
}

fn start_node(
    stand: &Stand,
    place: &Place,
    program: &Path,
    name: &str,
    subcommand: &str,
) -> Outcome<Child> {
    if !program.is_file() {
        return Err(format!("{} is not built", program.display()).into());
    }
    let cpus: Vec<_> = place.cpus.iter().map(usize::to_string).collect();
    let mut command = inside(place, &tools::find("prlimit")?)?;
    command
        .arg(format!("--data={}", u64::from(place.memory_mib) << 20))
        .arg(tools::find("taskset")?)
        .args(["--cpu-list", &cpus.join(",")])
        .arg(program)
        .args([subcommand, "--lab"])
        .arg(stand.config.join("weather-forecast-lab.yaml"))
        .arg(stand.config.join("weather-forecast-project.yaml"))
        .arg(
            stand
                .config
                .join(format!("weather-forecast-{}.yaml", place.name)),
        );
    for experiment in ["temp-eval", "window-eval"] {
        let file = stand
            .config
            .join(format!("weather-forecast-{experiment}.yaml"));
        if name == "valley" && file.exists() {
            command.arg(format!("--{experiment}")).arg(file);
        }
    }
    command.stdout(Stdio::piped()).stderr(stand.log_file(name)?);
    Ok(command.spawn()?)
}

/// Parses `Cpus_allowed_list`, for example `0-3,8`.
fn allowed_cpus(status: &str) -> Outcome<Vec<usize>> {
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .ok_or("the kernel does not report allowed CPUs")?;
    let mut cpus = Vec::new();
    for part in list.trim().split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        cpus.extend(first.parse::<usize>()?..=last.parse()?);
    }
    Ok(cpus)
}

/// Different processors for each node, shared only when there are too few of them.
fn take_cpus(cpus: &[usize], skip: u32, count: u32) -> Vec<usize> {
    let mut taken: Vec<_> = cpus
        .iter()
        .copied()
        .cycle()
        .skip(skip as usize % cpus.len().max(1))
        .take((count as usize).min(cpus.len()))
        .collect();
    taken.sort_unstable();
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processors_are_split_between_nodes() {
        let cpus = allowed_cpus("Name:\tx\nCpus_allowed_list:\t0-3,8\n").unwrap();
        assert_eq!(cpus, [0, 1, 2, 3, 8]);
        assert_eq!(take_cpus(&cpus, 0, 3), [0, 1, 2]);
        assert_eq!(take_cpus(&cpus, 3, 2), [3, 8]);
        assert_eq!(take_cpus(&cpus, 0, 10), [0, 1, 2, 3, 8]);
        assert_eq!(take_cpus(&cpus, 10, 2), [0, 1]);
        assert!(allowed_cpus("Name:\tx\n").is_err());
    }
}

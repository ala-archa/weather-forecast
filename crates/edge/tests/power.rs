//! Loss of power at every step of an installation, scenario A04 of the specification.
//!
//! A killed process leaves its writes with the kernel, a lost power does not. The system
//! calls of a real import are recorded by strace and repeated on a model of a disk that keeps
//! only what it must: contents after `fsync` of the file, names after `fsync` of the
//! directory. After every call the node is started from what the disk would hold.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;

use ala::domain::Mode;
use ala::geo::{Grid, Zone};
use ala::store::{ReleaseReader, ReleaseStore};
use ala::wire::Expected;

use common::{Edge, marked, text};

/// Below the state directory of the node, a directory has no contents.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

const CALLS: &str = "trace=openat,mkdir,rename,unlink,unlinkat,rmdir,write,pwrite64,writev,\
                     ftruncate,fallocate,fsync,fdatasync";
const ROOT: usize = 0;

/// What the system sees now and what would be left without power.
#[derive(Default)]
struct Kept<T> {
    now: T,
    kept: T,
}

enum Node {
    File(Kept<Vec<u8>>),
    Dir(Kept<BTreeMap<String, usize>>),
}

/// What was not synchronized and is gone. A disk may write more than it was told to, names
/// and contents apart.
#[derive(Clone, Copy, Debug)]
enum Loss {
    Everything,
    Names,
    Contents,
}

struct Disk {
    nodes: Vec<Node>,
}

impl Disk {
    /// Everything that is there now has been on the disk for a long time.
    fn of(tree: &Tree) -> Self {
        let mut disk = Self {
            nodes: vec![Node::Dir(Kept::default())],
        };
        for (path, contents) in tree {
            disk.create(path, contents.is_none());
            if let Some(bytes) = contents {
                disk.file(path).now.clone_from(bytes);
            }
            disk.sync(path);
        }
        for (path, _) in tree.iter().filter(|(_, contents)| contents.is_none()) {
            disk.sync(path);
        }
        disk.sync("");
        disk
    }

    fn find(&self, path: &str) -> Option<usize> {
        let mut names = path.split('/').filter(|name| !name.is_empty());
        names.try_fold(ROOT, |at, name| match &self.nodes[at] {
            Node::Dir(dir) => dir.now.get(name).copied(),
            Node::File(_) => None,
        })
    }

    fn file(&mut self, path: &str) -> &mut Kept<Vec<u8>> {
        let node = self.find(path).expect(path);
        match &mut self.nodes[node] {
            Node::File(file) => file,
            Node::Dir(_) => panic!("{path} is a directory"),
        }
    }

    /// The directory of a path and the name in it.
    fn place<'a>(&mut self, path: &'a str) -> (&mut BTreeMap<String, usize>, &'a str) {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let node = self.find(dir).expect(dir);
        match &mut self.nodes[node] {
            Node::Dir(dir) => (&mut dir.now, name),
            Node::File(_) => panic!("{dir} is a file"),
        }
    }

    fn create(&mut self, path: &str, is_dir: bool) {
        let number = self.nodes.len();
        self.nodes.push(if is_dir {
            Node::Dir(Kept::default())
        } else {
            Node::File(Kept::default())
        });
        let (dir, name) = self.place(path);
        dir.insert(name.to_owned(), number);
    }

    fn remove(&mut self, path: &str) -> usize {
        let (dir, name) = self.place(path);
        dir.remove(name).expect(path)
    }

    fn sync(&mut self, path: &str) {
        let node = self.find(path).expect(path);
        match &mut self.nodes[node] {
            Node::File(file) => file.kept.clone_from(&file.now),
            Node::Dir(dir) => dir.kept.clone_from(&dir.now),
        }
    }

    fn repeat(&mut self, call: &Call) {
        let path = &call.path;
        match call.name.as_str() {
            "openat" => {
                if call.has("O_CREAT") && self.find(path).is_none() {
                    self.create(path, false);
                }
                if call.has("O_TRUNC") {
                    self.file(path).now.clear();
                }
            }
            "mkdir" => self.create(path, true),
            "rename" => {
                let node = self.remove(path);
                let (dir, name) = self.place(call.target.as_ref().unwrap());
                dir.insert(name.to_owned(), node);
            }
            "unlink" | "unlinkat" | "rmdir" => {
                self.remove(path);
            }
            // The program writes only new files in this way, from their beginning.
            "write" => self.file(path).now.extend(call.bytes.as_ref().unwrap()),
            "pwrite64" => {
                let (bytes, start) = (call.bytes.as_ref().unwrap(), call.last_number());
                let now = &mut self.file(path).now;
                now.resize(now.len().max(start + bytes.len()), 0);
                now[start..start + bytes.len()].copy_from_slice(bytes);
            }
            "ftruncate" => {
                let length = call.last_number();
                self.file(path).now.resize(length, 0);
            }
            "fsync" | "fdatasync" => self.sync(path),
            other => panic!("the model does not know {other}"),
        }
    }

    fn now(&self) -> Tree {
        self.tree(|dir| &dir.now, |file| &file.now)
    }

    fn without_power(&self, loss: Loss) -> Tree {
        match loss {
            Loss::Everything => self.tree(|dir| &dir.kept, |file| &file.kept),
            Loss::Names => self.tree(|dir| &dir.kept, |file| &file.now),
            Loss::Contents => self.tree(|dir| &dir.now, |file| &file.kept),
        }
    }

    fn tree(
        &self,
        names: impl Fn(&Kept<BTreeMap<String, usize>>) -> &BTreeMap<String, usize>,
        contents: impl Fn(&Kept<Vec<u8>>) -> &Vec<u8>,
    ) -> Tree {
        let mut tree = Tree::new();
        let mut waiting = vec![(String::new(), ROOT)];
        while let Some((path, node)) = waiting.pop() {
            let contents = match &self.nodes[node] {
                Node::File(file) => Some(contents(file).clone()),
                Node::Dir(dir) => {
                    let inside = names(dir).iter();
                    waiting.extend(inside.map(|(name, node)| (format!("{path}/{name}"), *node)));
                    None
                }
            };
            if node != ROOT {
                tree.insert(path[1..].to_owned(), contents);
            }
        }
        tree
    }
}

/// One successful system call on something below the state directory of the node.
struct Call {
    name: String,
    args: Vec<String>,
    path: String,
    /// The second path of a renaming.
    target: Option<String>,
    bytes: Option<Vec<u8>>,
}

impl Call {
    /// Strings and paths are hexadecimal, so commas and quotes stand only between them.
    fn parse(line: &str) -> Option<Self> {
        let (name, rest) = line.split_once('(')?;
        let (args, result) = rest.rsplit_once(") = ")?;
        if result.starts_with('-') {
            return None;
        }
        let args: Vec<_> = args.split(", ").map(str::to_owned).collect();
        let quoted = |arg: &String| arg.strip_prefix('"')?.strip_suffix('"').map(unescaped);
        let opened = |arg: &String| arg.split_once('<')?.1.strip_suffix('>').map(unescaped);
        let string = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        let whole = |arg: &String| quoted(arg).map(string);
        let (path, target) = match name {
            "openat" => (whole(&args[1])?, None),
            "unlinkat" => {
                let (dir, name) = (string(opened(&args[0])?), whole(&args[1])?);
                (format!("{dir}/{name}"), None)
            }
            "rename" => (whole(&args[0])?, whole(&args[1])),
            "mkdir" | "unlink" | "rmdir" => (whole(&args[0])?, None),
            // The rest have an open file. A removed one leaves nothing on the disk.
            _ => (string(opened(&args[0])?), None),
        };
        let path = below_state(&path)?;
        let bytes = matches!(name, "write" | "pwrite64").then(|| quoted(&args[1]).unwrap());
        Some(Self {
            name: name.to_owned(),
            target: target.map(|target| below_state(&target).unwrap()),
            args,
            path,
            bytes,
        })
    }

    fn has(&self, flag: &str) -> bool {
        self.args[2].split('|').any(|one| one == flag)
    }

    fn last_number(&self) -> usize {
        self.args.last().unwrap().parse().unwrap()
    }
}

fn unescaped(text: &str) -> Vec<u8> {
    let codes = text.split("\\x").skip(1);
    codes
        .map(|code| u8::from_str_radix(code, 16).expect(code))
        .collect()
}

/// The shared memory of SQLite is left out, it is made anew after a start.
fn below_state(path: &str) -> Option<String> {
    let below = path.split_once("/state/edge")?.1.trim_start_matches('/');
    (!below.ends_with("-shm")).then(|| below.to_owned())
}

fn read(root: &Path, below: &str, tree: &mut Tree) {
    for entry in fs::read_dir(root.join(below)).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let path = format!("{below}{name}");
        if entry.file_type().unwrap().is_dir() {
            read(root, &format!("{path}/"), tree);
            tree.insert(path, None);
        } else {
            tree.insert(path, Some(fs::read(entry.path()).unwrap()));
        }
    }
}

/// Starts the node from this disk. Returns the active release, all of it is there.
fn started(dir: &Path, tree: &Tree) -> u64 {
    if dir.exists() {
        fs::remove_dir_all(dir).unwrap();
    }
    fs::create_dir(dir).unwrap();
    for (path, contents) in tree {
        match contents {
            Some(bytes) => fs::write(dir.join(path), bytes).unwrap(),
            None => fs::create_dir(dir.join(path)).unwrap(),
        }
    }
    let expected = Expected {
        mode: Mode::Synthetic,
        stream: "demo-area7-v1".parse().unwrap(),
        grid: Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
    };
    let store = ReleaseStore::open(dir, expected, 120, 2).unwrap();
    let active = ReleaseReader::new(dir).active().unwrap().unwrap();
    for entry in active.manifest().objects() {
        active.packed(entry).unwrap();
    }
    let seq = active.manifest().release().seq;
    assert_eq!(store.state().unwrap().high_water, seq.get());
    let releases = fs::read_dir(dir.join("releases")).unwrap().count();
    assert_eq!(releases as u64, seq.get());
    seq.get()
}

#[test]
fn lost_power_leaves_a_whole_release() {
    let edge = Edge::new("power");
    let [first, second] = [1, 2].map(|seq| {
        let dir = edge.dir.join(format!("release-{seq}"));
        marked(&dir, seq);
        dir
    });
    assert!(edge.import(&first).status.success());
    let mut before = Tree::new();
    read(&edge.root(), "", &mut before);

    let trace = edge.dir.join("trace");
    let import = edge.command(&second);
    let output = Command::new("strace")
        .args(["-y", "-xx", "-s", "1000000", "-e", CALLS, "-o"])
        .arg(&trace)
        .arg(import.get_program())
        .args(import.get_args())
        .output()
        .expect("strace is needed");
    assert!(output.status.success(), "{}", text(&output));

    let mut disk = Disk::of(&before);
    assert!(disk.now() == before && disk.without_power(Loss::Everything) == before);
    let mut known = HashSet::new();
    let mut states = Vec::new();
    let recorded = fs::read_to_string(&trace).unwrap();
    for call in recorded.lines().filter_map(Call::parse) {
        disk.repeat(&call);
        for loss in [Loss::Everything, Loss::Names, Loss::Contents] {
            let tree = disk.without_power(loss);
            if known.insert(tree.clone()) {
                states.push((format!("{loss:?} after {} {}", call.name, call.path), tree));
            }
        }
    }
    // The model has seen all that the program did.
    let mut after = Tree::new();
    read(&edge.root(), "", &mut after);
    assert!(disk.now() == after);

    let parts = 8;
    let mut found = vec![0; states.len()];
    thread::scope(|scope| {
        let workers = (0..parts).map(|part| {
            let (states, dir) = (&states, edge.dir.join(format!("disk-{part}")));
            scope.spawn(move || {
                let own = states.iter().enumerate().skip(part).step_by(parts);
                own.map(|(number, (what, tree))| {
                    println!("{what}");
                    (number, started(&dir, tree))
                })
                .collect::<Vec<_>>()
            })
        });
        for worker in workers.collect::<Vec<_>>() {
            for (number, seq) in worker.join().unwrap() {
                found[number] = seq;
            }
        }
    });
    assert!(found.contains(&1) && found.contains(&2));
    // The program has told that the release is active, so it can not be lost any more.
    for loss in [Loss::Everything, Loss::Names, Loss::Contents] {
        let tree = disk.without_power(loss);
        let number = states.iter().position(|(_, state)| *state == tree);
        assert_eq!(found[number.unwrap()], 2, "{loss:?}");
    }
    println!("{} different disks", states.len());
}

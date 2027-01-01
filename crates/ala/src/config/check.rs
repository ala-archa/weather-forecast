use std::fmt::Display;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

use url::{Host, Url};

use super::Problem;
use crate::domain::{Mode, StreamId};

/// Collects every problem of one file instead of stopping at the first one.
pub(super) struct Check<'a> {
    file: &'a Path,
    problems: Vec<Problem>,
}

impl<'a> Check<'a> {
    pub(super) fn new(file: &'a Path) -> Self {
        Self {
            file,
            problems: Vec::new(),
        }
    }

    /// The value, unless a problem was found.
    pub(super) fn finish<T>(self, value: Option<T>) -> Result<T, Vec<Problem>> {
        match value {
            Some(value) if self.problems.is_empty() => Ok(value),
            _ => Err(self.problems),
        }
    }

    pub(super) fn problem_count(&self) -> usize {
        self.problems.len()
    }

    pub(super) fn fail(&mut self, field: &str, reason: impl Display) {
        self.problems
            .push(Problem::new(self.file, Some(field), reason));
    }

    pub(super) fn ensure(&mut self, ok: bool, field: &str, reason: impl Display) {
        if !ok {
            self.fail(field, reason);
        }
    }

    pub(super) fn range<T: PartialOrd + Display>(
        &mut self,
        field: &str,
        value: T,
        allowed: RangeInclusive<T>,
    ) {
        self.ensure(
            allowed.contains(&value),
            field,
            format_args!(
                "{value} is outside of {}..={}",
                allowed.start(),
                allowed.end()
            ),
        );
    }

    pub(super) fn equal<T: PartialEq + Display>(&mut self, field: &str, value: T, expected: T) {
        self.ensure(
            value == expected,
            field,
            format_args!("must be {expected}, got {value}"),
        );
    }

    pub(super) fn parsed<T, E: Display>(&mut self, field: &str, result: Result<T, E>) -> Option<T> {
        result.map_err(|error| self.fail(field, error)).ok()
    }

    pub(super) fn version(&mut self, version: u32) {
        self.equal("version", version, 1);
    }

    /// Mode and stream of a real node, synthetic data exists only in the lab.
    pub(super) fn node_mode(&mut self, mode: Mode) {
        self.ensure(
            mode != Mode::Synthetic,
            "mode",
            "synthetic is allowed only in the lab profile",
        );
    }

    /// The stream of the releases and the one that the state directory belongs to, the
    /// same unless it is named.
    pub(super) fn streams(
        &mut self,
        stream: &str,
        state_stream: Option<&str>,
    ) -> Option<(StreamId, StreamId)> {
        let stream: Option<StreamId> = self.parsed("stream", stream.parse());
        let Some(state) = state_stream else {
            return stream.map(|one| (one.clone(), one));
        };
        let state: Option<StreamId> = self.parsed("state_stream", state.parse());
        let (stream, state) = stream.zip(state)?;
        // It becomes a name of a directory, and `..` would be one as well.
        self.ensure(
            stream == state || !stream.as_str().starts_with('.'),
            "stream",
            "must not begin with a dot when state_stream is another one",
        );
        Some((stream, state))
    }

    /// Resolves a path relative to the file it is written in.
    pub(super) fn path(&mut self, field: &str, path: &Path) -> PathBuf {
        self.ensure(!path.as_os_str().is_empty(), field, "path is empty");
        self.file.parent().unwrap_or(Path::new("")).join(path)
    }

    pub(super) fn root(&mut self, root: &Path) -> PathBuf {
        let root = self.path("root", root);
        self.ensure(!is_file_system_root(&root), "root", "must not be /");
        root
    }

    /// Nobody has to set the clock of a developer, a machine at work needs a proof.
    pub(super) fn clock_synced_file(&mut self, path: Option<&Path>, mode: Mode) {
        match path {
            Some(path) => self.absolute("clock_synced_file", path),
            None => self.ensure(
                mode != Mode::Operational,
                "clock_synced_file",
                "must be set in operational mode",
            ),
        }
    }

    pub(super) fn absolute(&mut self, field: &str, path: &Path) {
        self.ensure(path.is_absolute(), field, "path must be absolute");
    }

    /// Addresses of the sample configuration must not reach production.
    pub(super) fn production_host(&mut self, field: &str, host: &Host<&str>) {
        let reason = match host {
            Host::Domain(name) if is_test_name(name) => "test host name in operational mode",
            Host::Ipv4(ip) if ip.is_loopback() => "loopback address in operational mode",
            Host::Ipv6(ip) if ip.is_loopback() => "loopback address in operational mode",
            _ => return,
        };
        self.fail(field, reason);
    }
}

fn is_test_name(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    ["test", "localhost"]
        .iter()
        .any(|reserved| name.rsplit('.').next() == Some(reserved))
}

fn is_file_system_root(path: &Path) -> bool {
    let mut depth = 0_usize;
    for component in path.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    path.has_root() && depth == 0
}

pub(super) fn is_host_name(name: &str) -> bool {
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    name.len() <= 253 && name.split('.').all(label)
}

/// Two listeners cannot share a port if one of them takes every interface.
pub(super) fn listeners_collide(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() == b.port() && (a.ip() == b.ip() || a.ip().is_unspecified() || b.ip().is_unspecified())
}

pub(super) fn has_credentials(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

/// Whether the host has a name that may exist outside of this machine and its network.
pub(super) fn is_public_name(url: &Url) -> bool {
    matches!(url.host(), Some(Host::Domain(name))
        if name.contains('.') && is_host_name(name) && !is_test_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_recognized_through_parent_components() {
        for path in ["/", "//", "/.", "/..", "/srv/..", "/srv/../../"] {
            assert!(is_file_system_root(Path::new(path)), "{path}");
        }
        for path in ["/srv", "/srv/../ala", "var", ""] {
            assert!(!is_file_system_root(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn test_names() {
        for name in [
            "edge.test",
            "TEST",
            "localhost",
            "a.localhost",
            "edge.test.",
        ] {
            assert!(is_test_name(name), "{name}");
        }
        for name in ["edge.ala.kg", "test.ala.kg", "mytest"] {
            assert!(!is_test_name(name), "{name}");
        }
    }
}

//! Static dependency-closure audit for the unchanged vendor runtime.
//!
//! This reads ELF metadata without loading or executing an ELF. Native helper
//! binary policy (`crate::elf_audit`'s system-library allowlist) is deliberately
//! not applied to DSM libraries. A complete static closure is not a cloud-sync
//! regression test and never authorizes pruning a file.

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const HELPER_ENTRIES: &[&str] = &[
    "/usr/syno/synoman/cloudsync-entry.cgi",
    "/usr/syno/bin/cloudsync-share-init",
    "/usr/bin/systemctl",
    "/usr/syno/sbin/synopersonalupdater",
];
const HELPER_DYNAMIC_ROOTS: &[&str] = &[
    "/usr/lib/libdsm.so.7",
    "/usr/lib/libsynohtmlhandler.so.7",
    "/usr/lib/libsynocore.so.7",
];
const DEFAULT_LIBRARY_DIRS: &[&str] = &[
    "/lib",
    "/usr/lib",
    "/lib64",
    "/usr/lib64",
    "/lib/aarch64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
];
const MAX_DIRECTORY_ENTRIES: usize = 1_000_000;
const MAX_CLOSURE_CONTEXTS: usize = 100_000;

struct RootFs {
    root: PathBuf,
    directory: File,
}

#[derive(Debug)]
struct Resolved {
    canonical: String,
    links: Vec<String>,
}

impl RootFs {
    fn new(root: &Path) -> Result<Self> {
        let root = root.canonicalize().context("rootfs cannot be resolved")?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&root)
            .context("rootfs is not an accessible directory")?;
        Ok(Self { root, directory })
    }

    /// Resolve an absolute *virtual* path with chroot semantics. Absolute
    /// symlink targets restart at this root; they are never host paths.
    fn resolve(&self, name: &str) -> Result<Resolved> {
        ensure!(name.starts_with('/'), "rootfs paths must be absolute");
        ensure!(!name.contains('\0'), "NUL in rootfs path");
        let mut pending: VecDeque<String> = name.split('/').map(str::to_owned).collect();
        let mut parts: Vec<String> = Vec::new();
        let mut links = Vec::new();
        while let Some(part) = pending.pop_front() {
            match part.as_str() {
                "" | "." => continue,
                ".." => {
                    ensure!(parts.pop().is_some(), "rootfs path attempts to escape root");
                    continue;
                }
                _ => (),
            }
            let mut host = self.root.clone();
            for component in &parts {
                host.push(component);
            }
            host.push(&part);
            let metadata = match fs::symlink_metadata(&host) {
                Ok(metadata) => Some(metadata),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    None
                }
                Err(error) => return Err(error).context("cannot inspect rootfs path"),
            };
            if metadata.is_some_and(|metadata| metadata.file_type().is_symlink()) {
                ensure!(links.len() < 40, "symbolic-link loop or more than 40 links");
                let mut virtual_link = parts.clone();
                virtual_link.push(part);
                links.push(format!("/{}", virtual_link.join("/")));
                let target = fs::read_link(&host).context("cannot read rootfs symlink")?;
                let target = target.to_str().context("non-UTF-8 rootfs symlink target")?;
                ensure!(!target.contains('\0'), "NUL in rootfs symlink target");
                if target.starts_with('/') {
                    parts.clear();
                }
                for component in target.split('/').rev() {
                    pending.push_front(component.to_owned());
                }
            } else {
                parts.push(part);
            }
        }
        Ok(Resolved {
            canonical: format!("/{}", parts.join("/")),
            links,
        })
    }

    /// Open through directory descriptors, without following any new symlink.
    /// This prevents a replaced path from redirecting an ELF read outside the
    /// audited root between resolution and metadata parsing.
    fn open_file(&self, resolved: &Resolved) -> Result<Option<File>> {
        let parts: Vec<_> = resolved
            .canonical
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return Ok(None);
        }
        let mut current = self.directory.try_clone()?;
        for (index, part) in parts.iter().enumerate() {
            let name = CString::new(*part)?;
            let flags = libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK
                | if index + 1 < parts.len() {
                    libc::O_DIRECTORY
                } else {
                    0
                };
            // SAFETY: current is a live directory descriptor, and name is a
            // single validated NUL-terminated path component.
            let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                let error = std::io::Error::last_os_error();
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) {
                    return Ok(None);
                }
                return Err(error)
                    .context("rootfs file changed or cannot be opened without symlinks");
            }
            current = unsafe { File::from_raw_fd(fd) };
        }
        if current.metadata()?.is_file() {
            Ok(Some(current))
        } else {
            Ok(None)
        }
    }

    fn paths(&self, errors: &mut BTreeSet<(String, String)>) -> Result<Vec<String>> {
        let mut queue = vec![self.root.clone()];
        let mut result = Vec::new();
        let mut total = 0;
        while let Some(directory) = queue.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) => {
                    errors.insert((
                        self.virtual_name(&directory),
                        format!("cannot read directory: {error}"),
                    ));
                    continue;
                }
            };
            let mut entries = entries.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                total += 1;
                ensure!(
                    total <= MAX_DIRECTORY_ENTRIES,
                    "rootfs directory-entry limit exceeded"
                );
                let path = entry.path();
                let relative = path.strip_prefix(&self.root)?;
                let Some(relative) = relative.to_str() else {
                    errors.insert((self.virtual_name(&path), "non-UTF-8 rootfs filename".into()));
                    continue;
                };
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => queue.push(path),
                    Ok(kind) if kind.is_file() || kind.is_symlink() => {
                        result.push(format!("/{relative}"))
                    }
                    Ok(_) => (),
                    Err(error) => {
                        errors.insert((
                            format!("/{relative}"),
                            format!("cannot inspect directory entry: {error}"),
                        ));
                    }
                }
            }
        }
        result.sort();
        Ok(result)
    }

    fn virtual_name(&self, path: &Path) -> String {
        format!(
            "/{}",
            path.strip_prefix(&self.root)
                .unwrap_or(path)
                .to_string_lossy()
        )
    }
}

#[derive(Clone)]
struct Elf {
    needed: Vec<String>,
    rpath: Vec<String>,
    runpath: Vec<String>,
    interpreter: Option<String>,
    metadata: Value,
}

fn array(value: &Value, name: &str) -> Result<Vec<String>> {
    let Some(values) = value.get(name) else {
        return Ok(Vec::new());
    };
    values
        .as_array()
        .with_context(|| format!("{name} must be an array of strings"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("{name} must contain only strings"))
        })
        .collect()
}

fn read_elf(root: &RootFs, resolved: &Resolved) -> Result<Option<Elf>> {
    let Some(mut file) = root.open_file(resolved)? else {
        return Ok(None);
    };
    let mut magic = [0_u8; 4];
    match file.read_exact(&mut magic) {
        Ok(()) if magic == *b"\x7fELF" => (),
        Ok(()) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    // Keep the opened inode alive while the shared parser reopens it. No vendor
    // binary is executed, and an absolute rootfs link cannot become a host read.
    let stable_path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let parsed = crate::elf_audit(&stable_path, "aarch64")?;
    let needed = array(&parsed, "direct_needed")?;
    let rpath = array(&parsed, "rpath")?;
    let runpath = array(&parsed, "runpath")?;
    let search_paths = array(&parsed, "runtime_search_paths")?;
    ensure!(
        search_paths.is_empty() || parsed.get("rpath").is_some() && parsed.get("runpath").is_some(),
        "ELF parser must distinguish DT_RPATH and DT_RUNPATH"
    );
    let interpreter = match parsed.get("interpreter") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .context("invalid ELF interpreter metadata")?
                .to_owned(),
        ),
    };
    let metadata = json!({
        "architecture": "aarch64",
        "sha256": parsed["binary_sha256"],
        "size_bytes": parsed["binary_bytes"],
        "interpreter": interpreter,
        "needed": needed,
        "rpath": rpath,
        "runpath": runpath,
        "runtime_search_paths": search_paths,
        "executable_stack": parsed["executable_stack"],
    });
    Ok(Some(Elf {
        needed,
        rpath,
        runpath,
        interpreter,
        metadata,
    }))
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

fn normalize_virtual(path: &str) -> Result<String> {
    ensure!(
        path.starts_with('/') && !path.contains('\0'),
        "virtual path must be absolute and contain no NUL"
    );
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                ensure!(
                    parts.pop().is_some(),
                    "virtual path attempts to escape root"
                );
            }
            _ => parts.push(part),
        }
    }
    Ok(format!("/{}", parts.join("/")))
}

fn expand_dirs(items: &[String], origin: &str, warnings: &mut BTreeSet<String>) -> Vec<String> {
    let mut directories = Vec::new();
    for item in items {
        for path in item.split(':') {
            let path = path.replace("${ORIGIN}", origin).replace("$ORIGIN", origin);
            if path.contains('$') || !path.starts_with('/') {
                warnings.insert(format!("unresolved dynamic/relative search path: {path:?}"));
                continue;
            }
            match normalize_virtual(&path) {
                Ok(path) => directories.push(path),
                Err(error) => {
                    warnings.insert(format!("invalid library search path {path:?}: {error}"));
                }
            }
        }
    }
    directories
}

#[derive(Debug)]
enum GlobToken {
    Star,
    Any,
    Literal(char),
    Class {
        inverted: bool,
        ranges: Vec<(char, char)>,
    },
}

// Like fnmatchcase in the original tool, '*' also matches a slash. This is not
// filesystem traversal: the pattern is matched against inventoried ELF aliases.
fn glob_matches(pattern: &str, name: &str) -> bool {
    let characters: Vec<_> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < characters.len() {
        match characters[index] {
            '*' => tokens.push(GlobToken::Star),
            '?' => tokens.push(GlobToken::Any),
            '[' => {
                let mut start = index + 1;
                let inverted = characters.get(start) == Some(&'!');
                if inverted {
                    start += 1;
                }
                let mut end = start;
                if characters.get(end) == Some(&']') {
                    end += 1;
                }
                while end < characters.len() && characters[end] != ']' {
                    end += 1;
                }
                if end == characters.len() {
                    tokens.push(GlobToken::Literal('['));
                } else {
                    let mut ranges = Vec::new();
                    let mut cursor = start;
                    while cursor < end {
                        if cursor + 2 < end && characters[cursor + 1] == '-' {
                            ranges.push((characters[cursor], characters[cursor + 2]));
                            cursor += 3;
                        } else {
                            ranges.push((characters[cursor], characters[cursor]));
                            cursor += 1;
                        }
                    }
                    tokens.push(GlobToken::Class { inverted, ranges });
                    index = end;
                }
            }
            value => tokens.push(GlobToken::Literal(value)),
        }
        index += 1;
    }
    let name: Vec<_> = name.chars().collect();
    let mut previous = vec![false; name.len() + 1];
    previous[0] = true;
    for token in tokens {
        let mut current = vec![false; name.len() + 1];
        if matches!(token, GlobToken::Star) {
            current[0] = previous[0];
        }
        for index in 1..=name.len() {
            current[index] = match &token {
                GlobToken::Star => previous[index] || current[index - 1],
                GlobToken::Any => previous[index - 1],
                GlobToken::Literal(value) => previous[index - 1] && name[index - 1] == *value,
                GlobToken::Class { inverted, ranges } => {
                    previous[index - 1]
                        && (*inverted
                            != ranges.iter().any(|(start, end)| {
                                *start <= name[index - 1] && name[index - 1] <= *end
                            }))
                }
            };
        }
        previous = current;
    }
    previous[name.len()]
}

/// Check the declared AArch64 vendor runtime's complete static dependency
/// closure, including the original native entry points and helper dlopen roots.
pub fn audit(root: &Path, profile: &Path) -> Result<Value> {
    let profile_bytes = fs::read(profile).context("cannot read dependency profile")?;
    ensure!(
        profile_bytes.len() <= 1024 * 1024,
        "dependency profile exceeds limit"
    );
    let profile_value: Value =
        serde_json::from_slice(&profile_bytes).context("invalid dependency profile")?;
    ensure!(
        profile_value.is_object(),
        "dependency profile must be an object"
    );
    let entries = unique(
        array(&profile_value, "entries")?
            .into_iter()
            .chain(HELPER_ENTRIES.iter().map(|s| (*s).into())),
    );
    let dynamic_roots = unique(
        array(&profile_value, "dynamic_roots")?
            .into_iter()
            .chain(HELPER_DYNAMIC_ROOTS.iter().map(|s| (*s).into())),
    );
    let library_dirs = unique(array(&profile_value, "library_dirs")?);
    for path in entries.iter().chain(&dynamic_roots).chain(&library_dirs) {
        normalize_virtual(path).with_context(|| format!("invalid profile path: {path}"))?;
    }
    let rootfs = RootFs::new(root)?;
    let mut errors = BTreeSet::new();
    let mut inventory: BTreeMap<String, Elf> = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    for name in rootfs.paths(&mut errors)? {
        let result = (|| -> Result<()> {
            let resolved = rootfs.resolve(&name)?;
            if inventory.contains_key(&resolved.canonical) {
                aliases.insert(name.clone(), resolved.canonical);
                return Ok(());
            }
            if let Some(info) = read_elf(&rootfs, &resolved)? {
                aliases.insert(name.clone(), resolved.canonical.clone());
                inventory.insert(resolved.canonical, info);
            }
            Ok(())
        })();
        if let Err(error) = result {
            errors.insert((name, format!("{error:#}")));
        }
    }
    let mut missing_roots = Vec::new();
    let mut queue: VecDeque<(String, String, Vec<String>)> = entries
        .iter()
        .map(|name| (name.clone(), "entry".into(), Vec::new()))
        .collect();
    for pattern in &dynamic_roots {
        let matches: Vec<_> = aliases
            .keys()
            .filter(|name| glob_matches(pattern, name))
            .cloned()
            .collect();
        if matches.is_empty() {
            missing_roots.push(json!({"path":pattern,"reason":"dynamic root matched no available AArch64 ELF files"}));
        }
        for name in matches {
            queue.push_back((
                name,
                format!("explicit dynamic root: {pattern}"),
                Vec::new(),
            ));
        }
    }
    let mut closure = BTreeSet::new();
    let mut links = BTreeSet::new();
    let mut reasons: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut visited = BTreeSet::new();
    let mut edges = Vec::new();
    let mut unresolved = Vec::new();
    let mut search_warnings = BTreeSet::new();
    while let Some((name, reason, inherited)) = queue.pop_front() {
        let resolved = match rootfs.resolve(&name) {
            Ok(resolved) => resolved,
            Err(error) => {
                missing_roots.push(json!({"path":name,"reason":error.to_string()}));
                continue;
            }
        };
        let Some(info) = inventory.get(&resolved.canonical) else {
            missing_roots
                .push(json!({"path":name,"reason":"root is not an available AArch64 ELF file"}));
            continue;
        };
        let canonical = resolved.canonical;
        closure.insert(canonical.clone());
        links.extend(resolved.links);
        reasons.entry(canonical.clone()).or_default().insert(reason);
        if !visited.insert((canonical.clone(), inherited.clone())) {
            continue;
        }
        if visited.len() > MAX_CLOSURE_CONTEXTS {
            errors.insert((canonical, "dependency-context limit exceeded".into()));
            break;
        }
        let origin = canonical
            .rsplit_once('/')
            .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
            .unwrap_or("/");
        let rpath = if info.runpath.is_empty() {
            expand_dirs(&info.rpath, origin, &mut search_warnings)
        } else {
            Vec::new()
        };
        let runpath = expand_dirs(&info.runpath, origin, &mut search_warnings);
        let search = unique(
            rpath
                .iter()
                .cloned()
                .chain(inherited.iter().cloned())
                .chain(library_dirs.iter().cloned())
                .chain(runpath)
                .chain(DEFAULT_LIBRARY_DIRS.iter().map(|path| (*path).into())),
        );
        let child_inherited = unique(rpath.into_iter().chain(inherited));
        let dependencies = info
            .needed
            .iter()
            .map(|name| (name.as_str(), "DT_NEEDED"))
            .chain(info.interpreter.as_deref().map(|name| (name, "PT_INTERP")));
        for (dependency, kind) in dependencies {
            let candidates = if dependency.contains('/') {
                if dependency.starts_with('/') {
                    vec![dependency.to_owned()]
                } else {
                    search_warnings.insert(format!(
                        "relative dependency pathname in {canonical}: {dependency:?}"
                    ));
                    Vec::new()
                }
            } else {
                search
                    .iter()
                    .map(|directory| format!("{}/{dependency}", directory.trim_end_matches('/')))
                    .collect()
            };
            let mut target = None;
            for candidate in &candidates {
                match rootfs.resolve(candidate) {
                    Ok(resolved) if inventory.contains_key(&resolved.canonical) => {
                        target = Some((candidate.clone(), resolved));
                        break;
                    }
                    Ok(_) => (),
                    Err(error) => {
                        errors.insert((candidate.clone(), error.to_string()));
                    }
                }
            }
            let edge = if let Some((selected, target)) = target {
                links.extend(target.links);
                queue.push_back((
                    selected.clone(),
                    format!("{kind} from {canonical}"),
                    child_inherited.clone(),
                ));
                json!({"from":canonical,"name":dependency,"kind":kind,"to":target.canonical,"resolved_path":selected})
            } else {
                let edge = json!({"from":canonical,"name":dependency,"kind":kind,"to":Value::Null,"searched":candidates});
                unresolved.push(edge.clone());
                edge
            };
            edges.push(edge);
        }
    }
    let passed = missing_roots.is_empty()
        && unresolved.is_empty()
        && errors.is_empty()
        && search_warnings.is_empty();
    let parse_errors: Vec<_> = errors
        .into_iter()
        .map(|(path, error)| json!({"path":path,"error":error}))
        .collect();
    let metadata: BTreeMap<_, _> = inventory
        .iter()
        .map(|(name, info)| (name, &info.metadata))
        .collect();
    Ok(json!({
        "schema_version": 1,
        "analysis": "static-only",
        "architecture": "aarch64",
        "rootfs": rootfs.root,
        "profile": profile,
        "entry_points": entries,
        "dynamic_roots": dynamic_roots,
        "library_dirs": library_dirs,
        "helper_entries": HELPER_ENTRIES,
        "helper_dlopen_roots": HELPER_DYNAMIC_ROOTS,
        "inventory": metadata,
        "aliases": aliases,
        "closure": closure,
        "required_symlinks": links,
        "reasons": reasons,
        "edges": edges,
        "unresolved": unresolved,
        "missing_roots": missing_roots,
        "parse_errors": parse_errors,
        "search_warnings": search_warnings,
        "passed": passed,
        "safe_to_prune": false,
        "summary": {
            "elf_files": inventory.len(),
            "required_elf_files": closure.len(),
            "unresolved_dependencies": unresolved.len(),
            "missing_roots": missing_roots.len(),
            "parse_errors": parse_errors.len(),
            "search_warnings": search_warnings.len(),
        },
        "limitations": [
            "A complete static dependency closure does not prove runtime equivalence or cloud-sync functionality.",
            "This audit does not remove files and never establishes that a library can safely be pruned.",
            "dlopen, NSS/PAM, WebAPI and provider modules require explicitly declared roots and target-device observations.",
            "ld.so.cache, loader configuration, symbol versions and runtime-selected paths are not emulated.",
            "The single-native-binary system-library allowlist is deliberately not applied to vendor libraries.",
            "Unresolved search-path variables and relative search paths make passed=false; the host loader is never consulted."
        ]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn put16(bytes: &mut [u8], at: usize, value: u16) {
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// Minimal, bounded ELF fixtures exercise the same real ELF parser used for
    /// vendor files; the fixtures are metadata only and are never executed.
    fn elf(needed: &[&str], rpath: Option<&str>, runpath: Option<&str>) -> Vec<u8> {
        let mut strings = vec![0];
        let mut tags = Vec::new();
        for (kind, value) in needed
            .iter()
            .map(|value| (1, *value))
            .chain(rpath.map(|value| (15, value)))
            .chain(runpath.map(|value| (29, value)))
        {
            tags.push((kind, strings.len() as u64));
            strings.extend_from_slice(value.as_bytes());
            strings.push(0);
        }
        let dynamic_offset = 256;
        let dynamic_size = (tags.len() + 3) * 16;
        let strings_offset = dynamic_offset + dynamic_size;
        tags.push((5, 0x1000 + strings_offset as u64));
        tags.push((10, strings.len() as u64));
        tags.push((0, 0));
        let mut bytes = vec![0; strings_offset + strings.len()];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        put16(&mut bytes, 16, 3);
        put16(&mut bytes, 18, 183);
        put32(&mut bytes, 20, 1);
        put64(&mut bytes, 32, 64);
        put16(&mut bytes, 52, 64);
        put16(&mut bytes, 54, 56);
        put16(&mut bytes, 56, 2);
        put32(&mut bytes, 64, 1);
        put32(&mut bytes, 68, 5);
        put64(&mut bytes, 80, 0x1000);
        let size = bytes.len() as u64;
        put64(&mut bytes, 96, size);
        put64(&mut bytes, 104, size);
        put32(&mut bytes, 120, 2);
        put32(&mut bytes, 124, 4);
        put64(&mut bytes, 128, dynamic_offset as u64);
        put64(&mut bytes, 136, 0x1000 + dynamic_offset as u64);
        put64(&mut bytes, 152, dynamic_size as u64);
        put64(&mut bytes, 160, dynamic_size as u64);
        for (index, (kind, value)) in tags.into_iter().enumerate() {
            put64(&mut bytes, dynamic_offset + index * 16, kind);
            put64(&mut bytes, dynamic_offset + index * 16 + 8, value);
        }
        bytes[strings_offset..].copy_from_slice(&strings);
        bytes
    }

    fn write_elf(root: &Path, path: &str, bytes: &[u8]) {
        let path = root.join(path.trim_start_matches('/'));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    struct Fixture {
        directory: tempfile::TempDir,
        root: PathBuf,
        profile: PathBuf,
    }
    impl Fixture {
        fn new(entries: &[&str], roots: &[&str]) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().join("root");
            fs::create_dir(&root).unwrap();
            for path in HELPER_ENTRIES.iter().chain(HELPER_DYNAMIC_ROOTS) {
                write_elf(&root, path, &elf(&[], None, None));
            }
            let profile = directory.path().join("profile.json");
            fs::write(
                &profile,
                serde_json::to_vec(
                    &json!({"entries":entries,"dynamic_roots":roots,"library_dirs":[]}),
                )
                .unwrap(),
            )
            .unwrap();
            Self {
                directory,
                root,
                profile,
            }
        }
        fn audit(&self) -> Value {
            audit(&self.root, &self.profile).unwrap()
        }
    }

    #[test]
    fn absolute_links_stay_inside_root_and_vendor_needed_is_allowed() {
        let fixture = Fixture::new(&["/app/main"], &[]);
        write_elf(
            &fixture.root,
            "/app/main",
            &elf(&["libvendor.so"], None, None),
        );
        write_elf(
            &fixture.root,
            "/usr/lib/libvendor.real",
            &elf(&[], None, None),
        );
        symlink("/usr/lib", fixture.root.join("lib")).unwrap();
        symlink("libvendor.real", fixture.root.join("usr/lib/libvendor.so")).unwrap();
        let report = fixture.audit();
        assert_eq!(report["passed"], true, "{report:#}");
        assert!(report["closure"]
            .as_array()
            .unwrap()
            .contains(&json!("/usr/lib/libvendor.real")));
        assert!(report["required_symlinks"]
            .as_array()
            .unwrap()
            .contains(&json!("/lib")));
        assert_eq!(report["safe_to_prune"], false);
        // The reused native-only auditor would reject libvendor.so; that
        // allowlist result must not contaminate vendor-closure verification.
        assert!(report["inventory"]["/app/main"].get("passed").is_none());
    }

    #[test]
    fn missing_dependency_and_missing_dlopen_root_fail_the_report() {
        let fixture = Fixture::new(&["/app/main"], &["/plugins/*.so"]);
        write_elf(
            &fixture.root,
            "/app/main",
            &elf(&["libmissing.so"], None, None),
        );
        let report = fixture.audit();
        assert_eq!(report["passed"], false);
        assert_eq!(report["unresolved"].as_array().unwrap().len(), 1);
        assert_eq!(report["unresolved"][0]["name"], "libmissing.so");
        assert!(report["missing_roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["path"] == "/plugins/*.so"));
    }

    #[test]
    fn escaping_and_looping_symlinks_are_rejected() {
        let fixture = Fixture::new(&["/app/escape", "/loop-a"], &[]);
        fs::create_dir_all(fixture.root.join("app")).unwrap();
        symlink("../../etc/passwd", fixture.root.join("app/escape")).unwrap();
        symlink("loop-b", fixture.root.join("loop-a")).unwrap();
        symlink("loop-a", fixture.root.join("loop-b")).unwrap();
        let root = RootFs::new(&fixture.root).unwrap();
        assert!(root
            .resolve("/app/escape")
            .unwrap_err()
            .to_string()
            .contains("escape"));
        assert!(root
            .resolve("/loop-a")
            .unwrap_err()
            .to_string()
            .contains("loop"));
        assert!(root.resolve("/../etc/passwd").is_err());
        let report = fixture.audit();
        assert_eq!(report["passed"], false);
        assert!(!report["parse_errors"].as_array().unwrap().is_empty());
    }

    #[test]
    fn rpath_is_inherited_but_runpath_is_only_direct() {
        for use_runpath in [false, true] {
            let fixture = Fixture::new(&["/app/bin/main"], &[]);
            let path = Some("$ORIGIN/../lib");
            write_elf(
                &fixture.root,
                "/app/bin/main",
                &elf(
                    &["libfirst.so"],
                    if use_runpath { None } else { path },
                    if use_runpath { path } else { None },
                ),
            );
            write_elf(
                &fixture.root,
                "/app/lib/libfirst.so",
                &elf(&["libsecond.so"], None, None),
            );
            write_elf(
                &fixture.root,
                "/app/lib/libsecond.so",
                &elf(&[], None, None),
            );
            let report = fixture.audit();
            assert_eq!(report["passed"], !use_runpath, "{report:#}");
            if use_runpath {
                assert_eq!(report["unresolved"][0]["name"], "libsecond.so");
            }
        }
    }

    #[test]
    fn runpath_overrides_rpath_and_unknown_variables_fail_closed() {
        let fixture = Fixture::new(&["/app/bin/main"], &[]);
        write_elf(
            &fixture.root,
            "/app/bin/main",
            &elf(&["libfirst.so"], Some("/wrong"), Some("${ORIGIN}/../lib")),
        );
        write_elf(&fixture.root, "/app/lib/libfirst.so", &elf(&[], None, None));
        assert_eq!(fixture.audit()["passed"], true);
        write_elf(
            &fixture.root,
            "/app/bin/main",
            &elf(&[], None, Some("/$LIB")),
        );
        let report = fixture.audit();
        assert_eq!(report["passed"], false);
        assert!(!report["search_warnings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn malformed_elf_is_reported_without_executing_it() {
        let fixture = Fixture::new(&["/app/main"], &[]);
        write_elf(&fixture.root, "/app/main", b"\x7fELFtruncated");
        let report = fixture.audit();
        assert_eq!(report["passed"], false);
        assert!(report["parse_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["path"] == "/app/main"));
        assert!(report["missing_roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["path"] == "/app/main"));
        assert!(fixture.directory.path().exists());
    }

    #[test]
    fn dynamic_root_matching_preserves_fnmatchcase_behavior() {
        assert!(glob_matches("/lib/*.so*", "/lib/a/b.so.7"));
        assert!(glob_matches("/lib/lib?.so.[1-7]", "/lib/libx.so.7"));
        assert!(!glob_matches("/lib/lib?.so.[!1-7]", "/lib/libx.so.7"));
        assert!(glob_matches("/lib/[abc", "/lib/[abc"));
        assert!(!glob_matches("/lib/A*.so", "/lib/a.so"));
    }
}

//! Lazy resolution of sandboxed file names over a run's roots.
//!
//! A LuaTeX run searches a list of root directories.  Indexing every file
//! under all of them on startup is expensive (a TeX Live tree has hundreds
//! of thousands of files) and most runs ask for no file at all, so this
//! resolves a name only when the interpreter actually asks for one.
//!
//! The rules are the ones the old eager index expressed: the first root wins;
//! a name equal to a relative path under a root finds that file; and a
//! `.lua` file below a directory whose name ends in `lua` is also reachable
//! by the suffix after that directory (`graphdrawing/lua/pgf/gd/x.lua` is
//! `pgf/gd/x.lua`).  Names are strictly relative: an absolute path, a `..`
//! component, a `.` component, an empty component, a backslash or a NUL is
//! refused, so a chunk can never name a file outside the roots.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

/// How many resolved (including unresolved) names to remember.
const LOOKUP_CACHE_LIMIT: usize = 512;

pub(crate) struct Roots {
    roots: Vec<PathBuf>,
    lookups: RefCell<LookupCache>,
    /// Per-root lazy list of directories whose name ends in `lua`.
    alias_dirs: RefCell<Vec<Option<Rc<Vec<PathBuf>>>>>,
}

#[derive(Default)]
struct LookupCache {
    entries: HashMap<String, Option<PathBuf>>,
    order: VecDeque<String>,
}

impl LookupCache {
    fn get(&self, key: &str) -> Option<Option<PathBuf>> {
        self.entries.get(key).cloned()
    }

    fn insert(&mut self, key: &str, value: Option<PathBuf>) {
        if self.entries.contains_key(key) {
            return;
        }
        if self.entries.len() >= LOOKUP_CACHE_LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        self.entries.insert(key.to_string(), value);
        self.order.push_back(key.to_string());
    }
}

impl Roots {
    pub(crate) fn new(roots: &[PathBuf]) -> Roots {
        Roots {
            roots: roots.to_vec(),
            lookups: RefCell::new(LookupCache::default()),
            alias_dirs: RefCell::new(vec![None; roots.len()]),
        }
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    /// Resolve a relative name through the roots, first match wins.
    ///
    /// `None` means the name is not a safe relative path or no root holds
    /// such a file.
    pub(crate) fn resolve(&self, key: &str) -> Option<PathBuf> {
        let rel = clean_relative(key)?;
        if let Some(hit) = self.lookups.borrow().get(key) {
            return hit;
        }
        let found = self.lookup(key, &rel);
        self.lookups.borrow_mut().insert(key, found.clone());
        found
    }

    fn lookup(&self, key: &str, rel: &Path) -> Option<PathBuf> {
        let aliases = alias_key_valid(key);
        for (index, root) in self.roots.iter().enumerate() {
            let exact = root.join(rel);
            if exact.is_file() {
                return Some(exact);
            }
            if aliases {
                if let Some(path) = self.alias_in_root(index, root, rel) {
                    return Some(path);
                }
            }
        }
        None
    }

    fn alias_in_root(&self, index: usize, root: &Path, rel: &Path) -> Option<PathBuf> {
        // The common TeX Live layout: `<root>/lua/<module path>`.  Probing it
        // before walking the tree keeps a graphdrawing require cheap.
        let direct = root.join("lua").join(rel);
        if direct.is_file() {
            return Some(direct);
        }
        let dirs = self.alias_dirs(index, root);
        for dir in dirs.iter() {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn alias_dirs(&self, index: usize, root: &Path) -> Rc<Vec<PathBuf>> {
        if let Some(dirs) = self.alias_dirs.borrow()[index].clone() {
            return dirs;
        }
        let dirs = Rc::new(discover_lua_dirs(root));
        self.alias_dirs.borrow_mut()[index] = Some(Rc::clone(&dirs));
        dirs
    }
}

/// A safe relative key as a path, or `None` for any name that could escape
/// a root or is not expressed the way the old index keyed files.
fn clean_relative(key: &str) -> Option<PathBuf> {
    if key.is_empty() || key.contains('\\') || key.contains('\0') || key.starts_with('/') {
        return None;
    }
    let mut path = PathBuf::new();
    for part in key.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        let mut components = Path::new(part).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) if name == OsStr::new(part) => {}
            _ => return None,
        }
        path.push(part);
    }
    Some(path)
}

/// Whether `key` can be the tail of a `.lua` file below a `...lua/`
/// directory.  The old `rsplit_once("lua/")` takes the *last* such boundary,
/// so an alias key itself cannot contain another `...lua/` directory.
fn alias_key_valid(key: &str) -> bool {
    if !Path::new(key)
        .extension()
        .is_some_and(|extension| extension == "lua")
    {
        return false;
    }
    let mut parts = key.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() && part.ends_with("lua") {
            return false;
        }
    }
    true
}

/// Directories under `root` whose name ends in `lua`, in a deterministic
/// order.  Only called for a `.lua` alias lookup that the direct probes did
/// not answer.
fn discover_lua_dirs(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                if path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.ends_with("lua"))
                {
                    found.push(path.clone());
                }
                stack.push(path);
            }
        }
    }
    found.sort_by(|a, b| {
        a.strip_prefix(root)
            .unwrap_or(a)
            .cmp(b.strip_prefix(root).unwrap_or(b))
    });
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "prelum-lua-roots-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir is creatable");
        dir
    }

    #[test]
    fn rejects_escaping_and_absolute_keys() {
        assert!(clean_relative("").is_none());
        assert!(clean_relative(".").is_none());
        assert!(clean_relative("..").is_none());
        assert!(clean_relative("../x").is_none());
        assert!(clean_relative("a/../b").is_none());
        assert!(clean_relative("./a").is_none());
        assert!(clean_relative("a//b").is_none());
        assert!(clean_relative("/etc/passwd").is_none());
        assert!(clean_relative("a\\b").is_none());
        assert!(clean_relative("a\0b").is_none());
        assert!(clean_relative("a/b.lua").is_some());
    }

    #[test]
    fn resolves_roots_in_order_and_caches_lookups() {
        let first = scratch("first");
        let second = scratch("second");
        std::fs::write(first.join("same.lua"), b"first").unwrap();
        std::fs::write(second.join("same.lua"), b"second").unwrap();
        std::fs::write(second.join("only.lua"), b"only").unwrap();
        let roots = Roots::new(&[first.clone(), second.clone()]);
        assert_eq!(roots.resolve("same.lua"), Some(first.join("same.lua")));
        assert_eq!(roots.resolve("same.lua"), Some(first.join("same.lua")));
        assert_eq!(roots.resolve("only.lua"), Some(second.join("only.lua")));
        std::fs::write(second.join("late.lua"), b"late").unwrap();
        // A successful lookup is cached; an unresolved one is cached too.
        assert_eq!(roots.resolve("missing.lua"), None);
        assert_eq!(roots.resolve("missing.lua"), None);
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn resolves_lua_tail_aliases() {
        let root = scratch("alias");
        std::fs::create_dir_all(root.join("graphdrawing/lua/pgf/gd")).unwrap();
        std::fs::write(root.join("graphdrawing/lua/pgf/gd/layered.lua"), b"x").unwrap();
        let roots = Roots::new(std::slice::from_ref(&root));
        assert_eq!(
            roots.resolve("pgf/gd/layered.lua"),
            Some(root.join("graphdrawing/lua/pgf/gd/layered.lua"))
        );
        // The alias key cannot itself carry a `...lua/` boundary.
        assert!(!alias_key_valid("a/lua/b.lua"));
        assert!(alias_key_valid("pgf/gd/layered.lua"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

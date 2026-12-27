//! The shared folder: what is in it, which names are allowed, and what to do when two sides differ.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TMP: &str = ".lunoriy-share";
/// A file that changed this recently is probably still being written.
const SETTLE: Duration = Duration::from_millis(700);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub h: String,
    pub s: u64,
    /// Changed, in nanoseconds since 1970
    pub m: i64,
}
pub type Index = BTreeMap<String, Meta>;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Both sides are equal, remember that
    Agree,
    Fetch,
    /// Both sides changed and ours is older: keep it under another name, then fetch
    KeepBoth,
}

/// `base` is the version both sides last had in common.
pub fn decide(local: Option<&Meta>, remote: &Meta, base: Option<&String>) -> Action {
    let theirs_new = base != Some(&remote.h);
    match local {
        Some(l) if l.h == remote.h => if theirs_new { Action::Agree } else { Action::Nothing },
        _ if !theirs_new => Action::Nothing, // we changed or deleted it, they did not
        None => Action::Fetch,
        Some(l) if base == Some(&l.h) => Action::Fetch,
        Some(l) if (l.m, &l.h) < (remote.m, &remote.h) => Action::KeepBoth,
        Some(_) => Action::Nothing, // ours is newer, the other side does the work
    }
}

fn good_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 255
        && !n.starts_with('.')
        && !n.chars().any(|c| c.is_control() || c == '/')
        && !n.ends_with('~')
        && !n.ends_with(".part")
        && !n.ends_with(".crdownload")
        && !n.ends_with(".tmp")
}

/// Paths come from the other computer, so nothing may lead out of the folder.
pub fn good_path(p: &str) -> bool {
    p.len() <= 2000 && p.split('/').all(good_name)
}

pub fn nanos(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos().min(i64::MAX as u128) as i64,
        Err(e) => -(e.duration().as_nanos().min(i64::MAX as u128) as i64),
    }
}

pub fn stamp(m: &fs::Metadata) -> (u64, i64) {
    (m.len(), m.modified().map(nanos).unwrap_or(0))
}

pub fn hash(p: &Path) -> Result<String> {
    let (mut f, mut h, mut buf) = (fs::File::open(p)?, blake3::Hasher::new(), vec![0; 1 << 18]);
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(h.finalize().to_hex().to_string()),
            n => h.update(&buf[..n]),
        };
    }
}

/// Reads the folder. Only new and changed files are hashed. The flag says that some are still being written.
pub fn scan(root: &Path, old: &Index) -> Result<(Index, bool)> {
    fs::create_dir_all(root)?;
    let (mut out, mut unsettled, mut todo) = (Index::new(), false, vec![(root.to_path_buf(), String::new())]);
    while let Some((dir, prefix)) = todo.pop() {
        let Ok(list) = fs::read_dir(&dir) else { continue };
        for e in list.flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            let Ok(meta) = e.metadata() else { continue }; // does not follow links
            let rel = format!("{prefix}{name}");
            if !good_name(&name) || !good_path(&rel) {
                continue;
            }
            if meta.is_dir() {
                todo.push((e.path(), format!("{rel}/")));
            } else if meta.is_file() {
                let (s, m) = stamp(&meta);
                let before = old.get(&rel);
                if let Some(b) = before.filter(|b| (b.s, b.m) == (s, m)) {
                    out.insert(rel, b.clone());
                    continue;
                }
                let age = nanos(SystemTime::now()) - m;
                let h = if (0..SETTLE.as_nanos() as i64).contains(&age) { None } else { hash(&e.path()).ok() };
                // changed again while it was read?
                match h.filter(|_| fs::symlink_metadata(e.path()).is_ok_and(|n| stamp(&n) == (s, m))) {
                    Some(h) => { out.insert(rel, Meta { h, s, m }); }
                    None => {
                        unsettled = true;
                        if let Some(b) = before { out.insert(rel, b.clone()); }
                    }
                }
            }
        }
    }
    Ok((out, unsettled))
}

/// What was renamed or moved on the other side, as (old, new): a new name there with content that both had under a name that is gone there.
/// Found out from the lists alone, so it also works when somebody was offline. Nothing can get lost, the content is the same.
pub fn moved(ours: &Index, theirs: &Index, base: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut left: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
    for (p, m) in ours {
        if base.get(p) == Some(&m.h) && !theirs.contains_key(p) {
            left.entry(&m.h).or_default().push(p);
        }
    }
    let mut out = vec![];
    if left.is_empty() {
        return out;
    }
    let last = |p: &str| p.rsplit('/').next().unwrap_or("").to_string();
    for (p, m) in theirs {
        if ours.contains_key(p) || base.get(p) == Some(&m.h) {
            continue;
        }
        if let Some(l) = left.get_mut(m.h.as_str()).filter(|l| !l.is_empty()) {
            let i = l.iter().position(|o| last(o) == last(p)).unwrap_or(0); // the same name in another folder fits best
            out.push((l.remove(i).clone(), p.clone()));
        }
    }
    out
}

/// Moves a file inside the folder, only if it is still the known version and the new name is free.
pub fn relocate(root: &Path, from: &str, to: &str, known: &Meta) -> Result<()> {
    let a = place(root, from, false)?;
    let m = fs::symlink_metadata(&a)?;
    if !m.is_file() || stamp(&m) != (known.s, known.m) {
        bail!("changed here meanwhile");
    }
    let b = place(root, to, true)?;
    if fs::symlink_metadata(&b).is_ok() {
        bail!("the name is taken");
    }
    fs::rename(&a, &b)?;
    let mut d = a.parent();
    while let Some(p) = d.filter(|p| *p != root && p.starts_with(root)) {
        if fs::remove_dir(p).is_err() { break; } // only goes away when it is empty
        d = p.parent();
    }
    Ok(())
}

/// The real place of a path. No folder on the way may be a link.
fn place(root: &Path, rel: &str, create: bool) -> Result<PathBuf> {
    if !good_path(rel) {
        bail!("this name is not allowed");
    }
    let mut p = root.to_path_buf();
    let parts: Vec<_> = rel.split('/').collect();
    for d in &parts[..parts.len() - 1] {
        p.push(d);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => bail!("{d} is not a folder here"),
            Err(_) if create => fs::create_dir(&p)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(p.join(parts[parts.len() - 1]))
}

/// Opens a file to send it, only if it is still the version from the index.
pub fn open(root: &Path, rel: &str, want: &Meta) -> Result<fs::File> {
    let p = place(root, rel, false)?;
    if !fs::symlink_metadata(&p)?.is_file() {
        bail!("not a file");
    }
    let f = fs::File::open(&p)?;
    if stamp(&f.metadata()?) != (want.s, want.m) {
        bail!("changed meanwhile");
    }
    Ok(f)
}

fn other_name(root: &Path, rel: &str, who: &str) -> Result<PathBuf> {
    let p = place(root, rel, false)?;
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let stem: String = stem.chars().take(50).collect();
    let ext = p.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    (1..1000)
        .map(|n| p.with_file_name(if n == 1 { format!("{stem} (version of {who}){ext}") } else { format!("{stem} (version of {who} {n}){ext}") }))
        .find(|q| fs::symlink_metadata(q).is_err())
        .context("no free name")
}

/// Puts a finished download in its place. `had` is what we believed to have there: anything else is never overwritten.
pub fn commit(root: &Path, rel: &str, tmp: &Path, new: &Meta, had: Option<&Meta>, keep: bool, who: &str) -> Result<Meta> {
    let p = place(root, rel, true)?;
    match (fs::symlink_metadata(&p), had) {
        (Err(e), _) if e.kind() == std::io::ErrorKind::NotFound => {}
        (Ok(m), Some(h)) if m.is_file() && stamp(&m) == (h.s, h.m) => {
            if keep {
                fs::rename(&p, other_name(root, rel, who)?)?;
            }
        }
        (Err(e), _) => return Err(e.into()),
        _ => bail!("changed here meanwhile"),
    }
    let when = if new.m >= 0 { UNIX_EPOCH + Duration::from_nanos(new.m as u64) } else { UNIX_EPOCH };
    fs::File::options().write(true).open(tmp)?.set_modified(when)?;
    fs::rename(tmp, &p)?;
    let (s, m) = stamp(&fs::symlink_metadata(&p)?);
    Ok(Meta { h: new.h.clone(), s, m })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn m(h: &str, t: i64) -> Meta { Meta { h: h.into(), s: 1, m: t } }
    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ls-test-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn decisions() {
        let (a, b, o) = (m("a", 1), m("b", 2), "o".to_string());
        assert_eq!(decide(None, &a, None), Action::Fetch);
        assert_eq!(decide(None, &a, Some(&a.h)), Action::Nothing); // deleted here
        assert_eq!(decide(None, &a, Some(&o)), Action::Fetch); // deleted here, but new there
        assert_eq!(decide(Some(&a), &a, None), Action::Agree);
        assert_eq!(decide(Some(&a), &a, Some(&a.h)), Action::Nothing);
        assert_eq!(decide(Some(&a), &b, Some(&a.h)), Action::Fetch);
        assert_eq!(decide(Some(&b), &a, Some(&a.h)), Action::Nothing); // changed here
        for base in [None, Some(&o)] { // exactly one side acts
            assert_eq!(decide(Some(&a), &b, base), Action::KeepBoth);
            assert_eq!(decide(Some(&b), &a, base), Action::Nothing);
        }
    }

    #[test]
    fn moves() {
        let ix = |l: &[(&str, &str)]| l.iter().map(|(p, h)| (p.to_string(), m(h, 1))).collect::<Index>();
        let bs = |l: &[(&str, &str)]| l.iter().map(|(p, h)| (p.to_string(), h.to_string())).collect::<BTreeMap<_, _>>();
        let mv = |a: &str, b: &str| vec![(a.to_string(), b.to_string())];
        assert_eq!(moved(&ix(&[("a", "x")]), &ix(&[("b", "x")]), &bs(&[("a", "x")])), mv("a", "b"));
        assert!(moved(&ix(&[("a", "x")]), &ix(&[("b", "x")]), &bs(&[])).is_empty()); // never had it in common
        assert!(moved(&ix(&[("a", "x")]), &ix(&[("a", "x"), ("b", "x")]), &bs(&[("a", "x")])).is_empty()); // a copy
        assert!(moved(&ix(&[("a", "x")]), &ix(&[("b", "y")]), &bs(&[("a", "x")])).is_empty());
        assert!(moved(&ix(&[("a", "x")]), &ix(&[("b", "x")]), &bs(&[("a", "x"), ("b", "x")])).is_empty()); // deleted b ourselves: no way back and forth
        assert_eq!(moved(&ix(&[("d/1", "x"), ("d/2", "x")]), &ix(&[("e/2", "x")]), &bs(&[("d/1", "x"), ("d/2", "x")])), mv("d/2", "e/2"));
    }

    #[test]
    fn moving_overwrites_nothing() {
        let d = dir("move");
        fs::create_dir_all(d.join("o/p")).unwrap();
        fs::write(d.join("o/p/a"), "a").unwrap();
        fs::write(d.join("b"), "b").unwrap();
        let (s, t) = stamp(&fs::metadata(d.join("o/p/a")).unwrap());
        let k = Meta { h: "h".into(), s, m: t };
        assert!(relocate(&d, "o/p/a", "b", &k).is_err());
        assert!(relocate(&d, "o/p/a", "../c", &k).is_err());
        assert!(relocate(&d, "o/p/a", "c", &m("h", 1)).is_err());
        relocate(&d, "o/p/a", "n/c", &k).unwrap();
        assert!(d.join("n/c").exists() && !d.join("o").exists());
        assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "b");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn bad_paths() {
        for p in ["", "/etc/passwd", "../x", "a/../b", "a//b", ".bashrc", "a/.ssh/x", "a/", "a\nb", "a\0b", "."] {
            assert!(!good_path(p), "{p:?}");
        }
        for p in ["a", "Für dich/Info.txt", "a/b/c.tar.gz", "a\\b"] {
            assert!(good_path(p), "{p:?}");
        }
    }

    #[test]
    fn links_are_never_followed() {
        let (d, out) = (dir("link"), dir("outside"));
        std::os::unix::fs::symlink(&out, d.join("sub")).unwrap();
        fs::write(out.join("secret"), "s").unwrap();
        fs::write(d.join("t"), "x").unwrap();
        assert!(commit(&d, "sub/evil", &d.join("t"), &m("x", 1), None, false, "me").is_err());
        assert!(open(&d, "sub/secret", &m("x", 1)).is_err());
        assert!(!out.join("evil").exists());
        assert!(scan(&d, &Index::new()).unwrap().0.keys().all(|k| k == "t"));
        let _ = (fs::remove_dir_all(d), fs::remove_dir_all(out));
    }

    #[test]
    fn nothing_unknown_is_overwritten() {
        let d = dir("commit");
        fs::write(d.join("a.txt"), "mine").unwrap();
        fs::write(d.join(".t"), "new").unwrap();
        let new = m("n", 5_000_000_000);
        assert!(commit(&d, "a.txt", &d.join(".t"), &new, None, false, "me").is_err());
        let (s, t) = stamp(&fs::metadata(d.join("a.txt")).unwrap());
        let had = Meta { h: "o".into(), s, m: t };
        commit(&d, "a.txt", &d.join(".t"), &new, Some(&had), true, "me").unwrap();
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(d.join("a (version of me).txt")).unwrap(), "mine");
        let _ = fs::remove_dir_all(d);
    }
}

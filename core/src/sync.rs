//! Connections, pairing and the exchange of files.
use crate::files::{self, Action, Index, Meta};
use anyhow::{Context, Result, bail};
use data_encoding::BASE32_NOPAD;
use iroh::{
    Endpoint, EndpointId, SecretKey,
    endpoint::{Connection, QuicTransportConfig, RecvStream, SendStream, presets},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};
use tokio::{sync::{Notify, Semaphore, watch}, time::{sleep, timeout}};

const SYNC: &[u8] = b"lunoriy-share/sync/1";
const PAIR: &[u8] = b"lunoriy-share/pair/1";
const FRAME: usize = 64 << 20;
const DAY: u64 = 86400;

#[derive(Serialize, Deserialize, Clone, Default)]
struct Peer {
    name: String,
    /// The version of each file both sides last had in common
    #[serde(default)]
    base: BTreeMap<String, String>,
}
#[derive(Serialize, Deserialize, Clone)]
struct Invite {
    token: String,
    until: u64,
    used: Option<String>,
}
#[derive(Serialize, Deserialize, Clone)]
struct State {
    name: String,
    folder: PathBuf,
    peers: BTreeMap<String, Peer>,
    invite: Option<Invite>,
}
#[derive(Serialize, Deserialize)]
struct Hello { token: String, name: String }
#[derive(Serialize, Deserialize)]
struct Welcome { ok: bool, name: String }
#[derive(Serialize, Deserialize, Default)]
struct Update { name: String, files: Index, gone: Vec<String> }
#[derive(Serialize, Deserialize)]
struct Want { path: String, hash: String, from: u64 }

struct Live { conn: Connection, remote: Arc<Mutex<Index>> }
#[derive(Serialize, Clone)]
struct Move { path: String, peer: String, size: u64, done: u64, incoming: bool, #[serde(skip)] key: u64 }
#[derive(Serialize, Clone)]
struct Past { path: String, peer: String, size: u64, incoming: bool, when: u64 }

pub struct App {
    dir: PathBuf,
    pub ep: Endpoint,
    st: Mutex<State>,
    files: Mutex<Index>,
    /// Goes up with every change of our files
    version: watch::Sender<u64>,
    /// Goes up with everything the window shows
    pub changed: watch::Sender<u64>,
    rescan: Notify,
    live: Mutex<HashMap<String, Live>>,
    dialing: Mutex<HashMap<String, (Instant, u32, bool)>>,
    moves: Mutex<Vec<Move>>,
    past: Mutex<VecDeque<Past>>,
    busy: Mutex<HashSet<String>>,
    problem: Mutex<Option<String>>,
    quiet: bool,
    /// Something to save that can wait a moment: after a crash it is found out again
    dirty: AtomicBool,
    /// The folder was read at least once: before that our list is empty and says nothing
    scanned: AtomicBool,
    /// Sent, but not yet seen in the list of the other side: they may still refuse it
    given: Mutex<HashMap<(String, String), String>>,
}

fn now() -> u64 { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) }
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }
fn clean(name: &str) -> String {
    let n: String = name.chars().filter(|c| !c.is_control() && *c != '/').take(40).collect();
    if n.trim().is_empty() { "Unknown".into() } else { n.trim().into() }
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    Ok(b)
}
fn write_private(p: &Path, data: &[u8]) -> Result<()> {
    let tmp = p.with_extension("new");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(std::fs::rename(tmp, p)?)
}
fn encode(id: &EndpointId, token: &[u8]) -> String {
    format!("share-{}", BASE32_NOPAD.encode(&[id.as_bytes().as_slice(), token].concat()).to_lowercase())
}
fn decode(code: &str) -> Option<(EndpointId, String)> {
    let c: String = code.split_whitespace().collect::<String>().to_uppercase();
    let b = BASE32_NOPAD.decode(c.strip_prefix("SHARE-")?.as_bytes()).ok().filter(|b| b.len() == 48)?;
    Some((EndpointId::from_bytes(b[..32].try_into().ok()?).ok()?, BASE32_NOPAD.encode(&b[32..])))
}

async fn put<T: Serialize>(s: &mut SendStream, v: &T) -> Result<()> {
    let b = serde_json::to_vec(v)?;
    if b.len() > FRAME { bail!("too many files"); }
    s.write_all(&(b.len() as u32).to_be_bytes()).await?;
    Ok(s.write_all(&b).await?)
}
async fn get<T: DeserializeOwned>(r: &mut RecvStream, max: usize) -> Result<T> {
    let mut n = [0; 4];
    r.read_exact(&mut n).await?;
    let n = u32::from_be_bytes(n) as usize;
    if n > max { bail!("message too long"); }
    let mut b = vec![0; n];
    r.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}

/// Shows a transfer as long as it lives.
struct Shown { app: Arc<App>, key: u64, last: Instant }
impl Shown {
    fn new(app: &Arc<App>, path: &str, peer: &str, size: u64, done: u64, incoming: bool) -> Result<Self> {
        let key = u64::from_ne_bytes(random()?);
        lock(&app.moves).push(Move { path: path.into(), peer: app.peer_name(peer), size, done, incoming, key });
        app.touch();
        Ok(Self { app: app.clone(), key, last: Instant::now() })
    }
    fn at(&mut self, done: u64) {
        if self.last.elapsed() > Duration::from_millis(150) {
            self.last = Instant::now();
            if let Some(m) = lock(&self.app.moves).iter_mut().find(|m| m.key == self.key) { m.done = done; }
            self.app.touch();
        }
    }
}
impl Drop for Shown {
    fn drop(&mut self) {
        lock(&self.app.moves).retain(|m| m.key != self.key);
        self.app.touch();
    }
}
struct Busy(Arc<App>, String);
impl Drop for Busy { fn drop(&mut self) { lock(&self.0.busy).remove(&self.1); } }

impl App {
    pub async fn start(dir: PathBuf) -> Result<Arc<Self>> {
        let (keyfile, statefile) = (dir.join("key"), dir.join("state.json"));
        let key: [u8; 32] = match std::fs::read(&keyfile) {
            Ok(k) => k.try_into().ok().context("the key file is damaged")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => { let k = random()?; write_private(&keyfile, &k)?; k }
            Err(e) => return Err(e.into()),
        };
        let st: State = match std::fs::read(&statefile) {
            Ok(b) => serde_json::from_slice(&b).context("state.json is damaged")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                name: clean(&std::env::var("USER").unwrap_or_default()),
                folder: std::env::var_os("LUNORIY_SHARE_FOLDER").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Share")),
                peers: BTreeMap::new(),
                invite: None,
            },
            Err(e) => return Err(e.into()),
        };
        let quic = QuicTransportConfig::builder().keep_alive_interval(Duration::from_secs(4)).max_idle_timeout(Some(Duration::from_secs(15).try_into()?)).build();
        let mut ep = Endpoint::builder(presets::N0).secret_key(SecretKey::from_bytes(&key)).alpns(vec![SYNC.to_vec(), PAIR.to_vec()]).transport_config(quic);
        if std::env::var_os("LUNORIY_SHARE_RELAY_ONLY").is_some() { ep = ep.clear_ip_transports(); } // for tests: as if no direct way existed
        let ep = ep.bind().await?;
        let app = Arc::new(Self {
            dir, ep, st: Mutex::new(st), files: Default::default(), version: watch::Sender::new(0), changed: watch::Sender::new(0), rescan: Notify::new(),
            live: Default::default(), dialing: Default::default(), moves: Default::default(), past: Default::default(), busy: Default::default(), problem: Default::default(),
            quiet: std::env::var_os("LUNORIY_SHARE_QUIET").is_some(), dirty: AtomicBool::new(false), scanned: AtomicBool::new(false), given: Default::default(),
        });
        app.save()?;
        tokio::spawn(app.clone().watch_folder());
        tokio::spawn(app.clone().accept());
        tokio::spawn(app.clone().dial());
        let a = app.clone();
        tokio::spawn(async move { a.ep.online().await; a.touch(); });
        Ok(app)
    }

    fn me(&self) -> String { self.ep.id().to_string() }
    pub fn touch(&self) { self.changed.send_modify(|v| *v += 1); }
    fn save(&self) -> Result<()> {
        let st = lock(&self.st); // held while writing, so an older state never wins
        write_private(&self.dir.join("state.json"), &serde_json::to_vec(&*st)?)
    }
    pub fn save_late(&self) {
        if self.dirty.swap(false, Relaxed) && let Err(e) = self.save() { self.trouble(Some(format!("Settings cannot be saved: {e}"))); }
    }
    fn folder(&self) -> PathBuf { lock(&self.st).folder.clone() }
    fn peer_name(&self, id: &str) -> String { lock(&self.st).peers.get(id).map(|p| p.name.clone()).unwrap_or_default() }
    fn trouble(&self, t: Option<String>) { *lock(&self.problem) = t; self.touch(); }

    pub fn status(&self) -> Value {
        let live: HashMap<String, (bool, usize)> = lock(&self.live).iter().map(|(k, l)| {
            (k.clone(), (l.conn.paths().iter().any(|p| p.is_selected() && p.is_ip()), lock(&l.remote).len()))
        }).collect();
        let st = lock(&self.st).clone();
        let files = lock(&self.files);
        json!({
            "id": self.me(), "name": st.name, "folder": st.folder, "online": !self.ep.addr().addrs.is_empty(),
            "files": files.len(), "bytes": files.values().map(|m| m.s).sum::<u64>(),
            "peers": st.peers.iter().map(|(id, p)| json!({"id": id, "name": p.name, "online": live.contains_key(id), "direct": live.get(id).is_some_and(|l| l.0), "files": live.get(id).map(|l| l.1)})).collect::<Vec<_>>(),
            "moves": *lock(&self.moves), "past": *lock(&self.past), "problem": *lock(&self.problem),
        })
    }

    // ---- pairing
    pub fn invite(&self) -> Result<String> {
        let mut st = lock(&self.st);
        if !st.invite.as_ref().is_some_and(|i| i.used.is_none() && i.until > now() + DAY / 2) {
            st.invite = Some(Invite { token: BASE32_NOPAD.encode(&random::<16>()?), until: now() + DAY, used: None });
        }
        let token = BASE32_NOPAD.decode(st.invite.as_ref().unwrap().token.as_bytes())?;
        drop(st);
        self.save()?;
        Ok(encode(&self.ep.id(), &token))
    }

    pub async fn join(&self, code: &str) -> Result<String> {
        let (id, token) = decode(code).context("This code is not complete. Copy all of it, from share- to the end.")?;
        if id == self.ep.id() { bail!("This is your own code. Send it to the other person."); }
        let conn = timeout(Duration::from_secs(25), self.ep.connect(id, PAIR)).await.ok().and_then(|r| r.ok())
            .context("The other computer does not answer. Lunoriy Share must be running there and both need internet.")?;
        let talk = async {
            let (mut s, mut r) = conn.open_bi().await?;
            let name = lock(&self.st).name.clone();
            put(&mut s, &Hello { token, name }).await?;
            s.finish()?;
            get::<Welcome>(&mut r, 4096).await
        };
        let w = timeout(Duration::from_secs(15), talk).await.context("The other computer does not answer.")??;
        conn.close(0u32.into(), b"done");
        if !w.ok { bail!("This code was already used or is older than a day. Ask for a new one."); }
        let name = clean(&w.name);
        self.add(&id.to_string(), &name)?;
        Ok(name)
    }

    fn add(&self, id: &str, name: &str) -> Result<()> {
        lock(&self.st).peers.entry(id.into()).or_default().name = name.into();
        lock(&self.dialing).remove(id);
        self.save()?;
        self.touch();
        Ok(())
    }

    async fn paired(self: Arc<Self>, conn: Connection) -> Result<()> {
        let id = conn.remote_id().to_string();
        let (mut s, mut r) = conn.accept_bi().await?;
        let h: Hello = get(&mut r, 4096).await?;
        let ok = {
            let mut st = lock(&self.st);
            match &mut st.invite {
                Some(i) if i.token == h.token && i.until > now() && i.used.as_ref().is_none_or(|u| *u == id) => { i.used = Some(id.clone()); true }
                _ => false,
            }
        };
        if ok {
            self.add(&id, &clean(&h.name))?;
            self.tell(&format!("{} is connected", clean(&h.name)), "Files in the shared folder now appear on both computers.");
        }
        let name = if ok { lock(&self.st).name.clone() } else { String::new() };
        put(&mut s, &Welcome { ok, name }).await?;
        s.finish()?;
        conn.closed().await;
        Ok(())
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        if lock(&self.st).peers.remove(id).is_none() { bail!("not connected with this computer"); }
        self.save()?;
        if let Some(l) = lock(&self.live).remove(id) { l.conn.close(1u32.into(), b"removed"); }
        self.touch();
        Ok(())
    }

    pub fn set_name(&self, name: &str) -> Result<()> {
        if name.trim().is_empty() { bail!("the name is empty"); }
        lock(&self.st).name = clean(name);
        self.save()?;
        self.version.send_modify(|v| *v += 1);
        self.touch();
        Ok(())
    }

    pub fn set_folder(&self, folder: &str) -> Result<()> {
        let p = PathBuf::from(folder);
        if !p.is_absolute() { bail!("not a full path"); }
        std::fs::create_dir_all(&p)?;
        let real = p.canonicalize()?;
        if real.parent().is_none() || std::env::var_os("HOME").is_some_and(|h| Path::new(&h).canonicalize().is_ok_and(|h| h.starts_with(&real))) {
            bail!("This would share your whole home folder. Choose a folder inside it.");
        }
        {
            let mut files = lock(&self.files); // always before st
            let mut st = lock(&self.st);
            if st.folder == p { return Ok(()); }
            st.folder = p;
            for q in st.peers.values_mut() { q.base.clear(); } // another folder has no common past
            files.clear();
            self.scanned.store(false, Relaxed);
        }
        self.save()?;
        for (_, l) in lock(&self.live).drain() { l.conn.close(2u32.into(), b"folder"); } // begin anew
        self.rescan.notify_one();
        self.touch();
        Ok(())
    }

    // ---- folder
    async fn watch_folder(self: Arc<Self>) {
        use notify::Watcher;
        let (mut at, mut watcher) = (PathBuf::new(), None);
        loop {
            let folder = self.folder();
            if at != folder || watcher.is_none() {
                let _ = std::fs::create_dir_all(folder.join(files::TMP));
                old_parts(&folder.join(files::TMP));
                let a = self.clone();
                watcher = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
                    if e.is_ok_and(|e| !e.kind.is_access() && e.paths.iter().any(|p| !p.components().any(|c| c.as_os_str() == files::TMP))) { a.rescan.notify_one(); }
                }).ok().and_then(|mut w| w.watch(&folder, notify::RecursiveMode::Recursive).ok().map(|_| w));
                at = folder.clone();
            }
            let old = lock(&self.files).clone();
            let (f, before) = (folder.clone(), old.clone());
            let mut pause = Duration::from_secs(30); // in case a change was not reported
            match tokio::task::spawn_blocking(move || files::scan(&f, &before)).await {
                Ok(Ok((new, unsettled))) => {
                    if unsettled { pause = Duration::from_millis(400); }
                    let mut files = lock(&self.files);
                    if self.folder() == folder && new == old { self.scanned.store(true, Relaxed); }
                    if self.folder() == folder && new != old {
                        if *files == old { *files = new; self.scanned.store(true, Relaxed); } else { pause = Duration::from_millis(50); } // a download came in between, look again
                        drop(files);
                        self.version.send_modify(|v| *v += 1);
                        self.touch();
                    }
                }
                Ok(Err(e)) => self.trouble(Some(format!("The shared folder cannot be read: {e}"))),
                Err(_) => {}
            }
            let _ = timeout(pause, self.rescan.notified()).await;
            sleep(Duration::from_millis(60)).await; // several changes at once
        }
    }

    // ---- connections
    async fn accept(self: Arc<Self>) {
        let room = Arc::new(Semaphore::new(32));
        while let Some(inc) = self.ep.accept().await {
            let Ok(permit) = room.clone().try_acquire_owned() else { inc.refuse(); continue };
            let app = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let Ok(Ok(conn)) = timeout(Duration::from_secs(15), async { anyhow::Ok(inc.accept()?.await?) }).await else { return };
                let id = conn.remote_id().to_string();
                if conn.alpn() == PAIR {
                    let _ = timeout(Duration::from_secs(20), app.paired(conn)).await;
                } else if lock(&app.st).peers.contains_key(&id) {
                    app.session(conn, id, false).await;
                } else {
                    conn.close(1u32.into(), b"unknown");
                }
            });
        }
    }

    /// Of two computers only the one with the smaller id calls, so there is one connection.
    async fn dial(self: Arc<Self>) {
        loop {
            self.save_late();
            let me = self.me();
            let ids: Vec<String> = lock(&self.st).peers.keys().filter(|p| **p > me).cloned().collect();
            for id in ids {
                if lock(&self.live).contains_key(&id) { continue; }
                {
                    let mut d = lock(&self.dialing);
                    let e = d.entry(id.clone()).or_insert((Instant::now(), 0, false));
                    if e.2 || e.0 > Instant::now() { continue; }
                    e.2 = true;
                }
                let app = self.clone();
                tokio::spawn(async move {
                    let conn = match id.parse::<EndpointId>() {
                        Ok(p) => timeout(Duration::from_secs(10), app.ep.connect(p, SYNC)).await.ok().and_then(|r| r.ok()),
                        Err(_) => None,
                    };
                    let begun = Instant::now();
                    if let Some(c) = conn { app.clone().session(c, id.clone(), true).await; }
                    let mut d = lock(&app.dialing);
                    let tries = if begun.elapsed() > Duration::from_secs(10) { 0 } else { d.get(&id).map_or(0, |e| e.1) + 1 };
                    d.insert(id, (Instant::now() + Duration::from_secs((tries as u64 * 2).clamp(1, 10)), tries, false));
                });
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    async fn session(self: Arc<Self>, conn: Connection, id: String, caller: bool) {
        let remote = Arc::new(Mutex::new(Index::new()));
        if let Some(old) = lock(&self.live).insert(id.clone(), Live { conn: conn.clone(), remote: remote.clone() }) { old.conn.close(3u32.into(), b"newer"); }
        self.touch();
        let _ = self.clone().talk(conn.clone(), id.clone(), caller, remote).await;
        conn.close(0u32.into(), b"bye");
        lock(&self.given).retain(|(who, _), _| *who != id);
        {
            let mut live = lock(&self.live);
            if live.get(&id).is_some_and(|l| l.conn.stable_id() == conn.stable_id()) { live.remove(&id); }
        }
        self.touch();
    }

    async fn talk(self: Arc<Self>, conn: Connection, id: String, caller: bool, remote: Arc<Mutex<Index>>) -> Result<()> {
        while !self.scanned.load(Relaxed) { sleep(Duration::from_millis(50)).await; }
        let (mut s, mut r) = if caller { conn.open_bi().await? } else { timeout(Duration::from_secs(20), conn.accept_bi()).await?? };
        let news = Arc::new(Notify::new());
        let tell = async {
            let (mut rx, mut sent, mut first, mut name) = (self.version.subscribe(), Index::new(), true, String::new());
            loop {
                rx.borrow_and_update();
                let (cur, mine) = (lock(&self.files).clone(), lock(&self.st).name.clone());
                let u = Update {
                    name: mine.clone(),
                    files: cur.iter().filter(|(k, v)| sent.get(*k) != Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect(),
                    gone: sent.keys().filter(|k| !cur.contains_key(*k)).cloned().collect(),
                };
                if first || name != mine || !u.files.is_empty() || !u.gone.is_empty() { put(&mut s, &u).await?; }
                (sent, first, name) = (cur, false, mine);
                news.notify_one(); // our own changes matter for what to fetch, too
                rx.changed().await?;
            }
            #[allow(unreachable_code)]
            anyhow::Ok(())
        };
        let hear = async {
            loop {
                let u: Update = get(&mut r, FRAME).await?;
                {
                    let mut rem = lock(&remote);
                    for k in u.gone { rem.remove(&k); }
                    rem.extend(u.files.into_iter().filter(|(k, v)| files::good_path(k) && v.h.len() == 64 && v.h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())));
                }
                let name = clean(&u.name);
                let renamed = lock(&self.st).peers.get_mut(&id).is_some_and(|p| std::mem::replace(&mut p.name, name.clone()) != name);
                if renamed { self.save()?; }
                self.touch();
                news.notify_one();
            }
            #[allow(unreachable_code)]
            anyhow::Ok(())
        };
        let serve = async {
            let room = Arc::new(Semaphore::new(8));
            loop {
                let (s, r) = conn.accept_bi().await?;
                let (permit, app, id) = (room.clone().acquire_owned().await?, self.clone(), id.clone());
                tokio::spawn(async move { let _p = permit; let _ = app.give(s, r, id).await; });
            }
            #[allow(unreachable_code)]
            anyhow::Ok(())
        };
        tokio::select! { x = tell => x, x = hear => x, x = serve => x, x = self.clone().pull(&conn, &id, &remote, &news) => x, _ = conn.closed() => Ok(()) }
    }

    /// Sends one file the other side asked for.
    async fn give(self: Arc<Self>, mut s: SendStream, mut r: RecvStream, id: String) -> Result<()> {
        let w: Want = timeout(Duration::from_secs(20), get(&mut r, 1 << 16)).await??;
        let meta = lock(&self.files).get(&w.path).filter(|m| m.h == w.hash).cloned();
        let folder = self.folder();
        let Some((file, meta)) = meta.and_then(|m| files::open(&folder, &w.path, &m).ok().map(|f| (f, m))) else {
            let _ = s.reset(1u32.into());
            self.rescan.notify_one();
            return Ok(());
        };
        let mut shown = Shown::new(&self, &w.path, &id, meta.s, w.from, false)?;
        let mut file = tokio::fs::File::from_std(file);
        tokio::io::AsyncSeekExt::seek(&mut file, std::io::SeekFrom::Start(w.from)).await?;
        let (mut buf, mut done) = (vec![0; 1 << 17], w.from);
        loop {
            let n = tokio::io::AsyncReadExt::read(&mut file, &mut buf).await?;
            if n == 0 { break; }
            s.write_all(&buf[..n]).await?;
            done += n as u64;
            shown.at(done);
        }
        s.finish()?;
        if s.stopped().await?.is_none() {
            lock(&self.given).insert((id.clone(), w.path.clone()), meta.h.clone()); self.remember(&w.path, &id, meta.s, false); }
        Ok(())
    }

    fn remember(&self, path: &str, id: &str, size: u64, incoming: bool) {
        let peer = self.peer_name(id);
        let mut p = lock(&self.past);
        p.push_front(Past { path: path.into(), peer, size, incoming, when: now() });
        p.truncate(40);
    }

    /// Fetches everything that is new on the other side, eight files at a time.
    async fn pull(self: Arc<Self>, conn: &Connection, id: &str, remote: &Mutex<Index>, news: &Notify) -> Result<()> {
        let mut failed: HashMap<(String, String), Instant> = HashMap::new();
        let mut run: tokio::task::JoinSet<(String, Meta, Result<bool>)> = tokio::task::JoinSet::new();
        let (mut active, mut got) = (HashSet::new(), Vec::<String>::new());
        loop {
            let (theirs, mut agreed) = (lock(remote).clone(), false);
            if !theirs.is_empty() { self.follow(id, &theirs, &active); }
            failed.retain(|_, t| t.elapsed() < Duration::from_secs(20));
            {
                let files = lock(&self.files).clone();
                let mut st = lock(&self.st);
                let Some(p) = st.peers.get_mut(id) else { bail!("removed") };
                for (path, r) in &theirs {
                    let l = files.get(path);
                    match files::decide(l, r, p.base.get(path)) {
                        Action::Nothing => {}
                        Action::Agree => { p.base.insert(path.clone(), r.h.clone()); agreed = true; }
                        a => {
                            if active.len() >= 8 || active.contains(path) || failed.contains_key(&(path.clone(), r.h.clone())) { continue; }
                            if !lock(&self.busy).insert(r.h.clone()) { continue; } // comes from somebody else already
                            active.insert(path.clone());
                            let (app, conn, id, path, r, l, b) = (self.clone(), conn.clone(), id.to_string(), path.clone(), r.clone(), l.cloned(), Busy(self.clone(), r.h.clone()));
                            run.spawn(async move { let _b = b; let x = app.fetch(&conn, &id, &path, &r, l, a == Action::KeepBoth).await; (path, r, x) });
                        }
                    }
                }
            }
            if agreed { self.dirty.store(true, Relaxed); }
            if active.is_empty() && !got.is_empty() {
                let body = if got.len() == 1 { got[0].clone() } else { format!("{} and {} more", got[0], got.len() - 1) };
                self.tell(&format!("New from {}", self.peer_name(id)), &body);
                got.clear();
            }
            tokio::select! {
                Some(x) = run.join_next(), if !run.is_empty() => {
                    let (path, meta, x) = x?;
                    active.remove(&path);
                    match x {
                        Ok(true) => { got.push(path); if lock(&self.problem).is_some() { self.trouble(None); } }
                        Ok(false) => { failed.insert((path, meta.h), Instant::now() - Duration::from_secs(18)); self.rescan.notify_one(); }
                        Err(e) => { self.trouble(Some(format!("{path}: {e:#}"))); failed.insert((path, meta.h), Instant::now()); }
                    }
                }
                _ = news.notified() => {}
                _ = sleep(Duration::from_secs(3)) => {}
            }
        }
    }

    /// Renames here what was renamed on the other side.
    fn follow(&self, id: &str, theirs: &Index, active: &HashSet<String>) {
        let mut any = false;
        {
            let mut files = lock(&self.files);
            let mut st = lock(&self.st);
            let folder = st.folder.clone();
            let Some(p) = st.peers.get_mut(id) else { return };
            // Their list shows what we sent: now both had it, even if it was renamed here since
            lock(&self.given).retain(|(who, path), h| {
                let there = who == id && theirs.get(path).is_some_and(|m| m.h == *h);
                if there { p.base.insert(path.clone(), h.clone()); }
                !there
            });
            // a name that neither side has any more is free for a new beginning
            let before = p.base.len();
            p.base.retain(|k, _| files.contains_key(k) || theirs.contains_key(k));
            if p.base.len() != before { self.dirty.store(true, Relaxed); }
            for (from, to) in files::moved(&files, theirs, &p.base) {
                if active.contains(&to) || active.contains(&from) { continue; }
                let Some(m) = files.get(&from).cloned() else { continue };
                if files::relocate(&folder, &from, &to, &m).is_err() { continue; } // then it simply comes as a new file
                files.remove(&from);
                p.base.remove(&from);
                p.base.insert(to.clone(), m.h.clone());
                files.insert(to, m);
                any = true;
            }
        }
        if any {
            self.dirty.store(true, Relaxed);
            self.version.send_modify(|v| *v += 1);
            self.touch();
        }
    }

    /// Ok(false): the file changed meanwhile, try again soon.
    async fn fetch(self: &Arc<Self>, conn: &Connection, id: &str, path: &str, want: &Meta, had: Option<Meta>, keep: bool) -> Result<bool> {
        let folder = self.folder();
        let tmp = folder.join(files::TMP).join(&want.h);
        std::fs::create_dir_all(folder.join(files::TMP))?;
        // a part from an interrupted transfer goes on where it stopped
        let (t, size) = (tmp.clone(), want.s);
        let (mut file, mut hash, mut done) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&t)?;
            if f.metadata()?.len() > size { f.set_len(0)?; }
            let (mut h, mut n, mut buf) = (blake3::Hasher::new(), 0u64, vec![0; 1 << 18]);
            loop { let k = f.read(&mut buf)?; if k == 0 { break; } h.update(&buf[..k]); n += k as u64; }
            Ok((f, h, n))
        }).await??;
        let mut shown = Shown::new(self, path, id, want.s, done, true)?;
        if done < want.s {
            let (mut s, mut r) = conn.open_bi().await?;
            put(&mut s, &Want { path: path.into(), hash: want.h.clone(), from: done }).await?;
            s.finish()?;
            loop {
                match r.read_chunk(1 << 17).await {
                    Ok(Some(c)) => {
                        done += c.len() as u64;
                        if done > want.s { bail!("more data than announced"); }
                        hash.update(&c);
                        file = tokio::task::spawn_blocking(move || file.write_all(&c).map(|_| file)).await??;
                        shown.at(done);
                    }
                    Ok(None) => break,
                    Err(_) => return Ok(false),
                }
            }
        }
        if done != want.s || hash.finalize().to_hex().as_str() != want.h {
            let _ = std::fs::remove_file(&tmp);
            return Ok(false);
        }
        drop(file);
        let who = lock(&self.st).name.clone();
        {
            let mut files = lock(&self.files);
            if self.folder() != folder { return Ok(false); }
            let meta = match files::commit(&folder, path, &tmp, want, had.as_ref(), keep, &who) {
                Err(e) if e.to_string() == "changed here meanwhile" => return Ok(false),
                x => x?,
            };
            files.insert(path.into(), meta);
        }
        if let Some(p) = lock(&self.st).peers.get_mut(id) { p.base.insert(path.into(), want.h.clone()); }
        self.dirty.store(true, Relaxed);
        self.remember(path, id, want.s, true);
        self.version.send_modify(|v| *v += 1);
        if keep { self.rescan.notify_one(); }
        Ok(true)
    }

    fn tell(&self, title: &str, body: &str) {
        if self.quiet { return; }
        let body = body.replace('&', "&amp;").replace('<', "&lt;");
        let child = tokio::process::Command::new("notify-send").args(["-a", "Lunoriy Share", "-i", "io.github.lunoriy.Share", "-h", "string:desktop-entry:io.github.lunoriy.Share", "--", title, &body]).spawn();
        if let Ok(mut c) = child { tokio::spawn(async move { let _ = c.wait().await; }); }
    }
}

/// Parts of transfers nobody finished for a week
fn old_parts(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let part = e.file_name().to_str().is_some_and(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit()));
        if part && e.metadata().ok().and_then(|m| m.modified().ok()?.elapsed().ok()).is_some_and(|a| a.as_secs() > 7 * DAY) { let _ = std::fs::remove_file(e.path()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes() {
        let id = SecretKey::from_bytes(&[7; 32]).public();
        let c = encode(&id, &[9; 16]);
        let (i, t) = decode(&format!("  {}\n", c)).unwrap();
        assert_eq!((i, t), (id, BASE32_NOPAD.encode(&[9; 16])));
        for bad in ["", "share-", "share-abc", &c[..c.len() - 2], &c[6..]] { assert!(decode(bad).is_none(), "{bad}"); }
    }
}

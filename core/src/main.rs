//! Lunoriy Share: keeps one folder the same on computers in different networks.
//! The daemon does the work, the window and the commands talk to it through a socket.
mod files;
mod sync;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

const HELP: &str = "lunoriy-share-core <command>
  daemon          do the work (started by systemd)
  invite          show a code for the other person (one person, 24 hours)
  join <code>     connect with the code of the other person
  status          who is connected, what is moving
  folder <path>   share another folder
  name <name>     how others see you
  remove <id>     disconnect somebody for good";

pub fn home() -> PathBuf {
    let var = |n| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("LUNORIY_SHARE_HOME").unwrap_or_else(|| {
        var("XDG_DATA_HOME").unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".local/share")).join("lunoriy-share")
    })
}

async fn ask(req: Value) -> Result<Value> {
    let s = UnixStream::connect(home().join("socket")).await.context("Lunoriy Share is not running: systemctl --user start lunoriy-share")?;
    let (r, mut w) = s.into_split();
    w.write_all(format!("{req}\n").as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(r).read_line(&mut line).await?;
    let v: Value = serde_json::from_str(&line)?;
    if let Some(e) = v["error"].as_str() {
        bail!("{e}");
    }
    Ok(v)
}

async fn client(app: Arc<sync::App>, s: UnixStream) -> Result<()> {
    let (r, mut w) = s.into_split();
    let mut lines = BufReader::new(r.take(1 << 16)).lines();
    let Some(line) = lines.next_line().await? else { return Ok(()) };
    let q: Value = serde_json::from_str(&line)?;
    let arg = q["arg"].as_str().unwrap_or("").trim().to_string();
    if q["cmd"] == "watch" {
        let mut rx = app.changed.subscribe();
        loop {
            rx.borrow_and_update();
            w.write_all(format!("{}\n", app.status()).as_bytes()).await?;
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            rx.changed().await?;
        }
    }
    let answer = match q["cmd"].as_str().unwrap_or("") {
        "status" => Ok(app.status()),
        "invite" => app.invite().map(|c| json!({"code": c})),
        "join" => app.join(&arg).await.map(|n| json!({"name": n})),
        "folder" => app.set_folder(&arg).map(|_| json!({"ok": true})),
        "name" => app.set_name(&arg).map(|_| json!({"ok": true})),
        "remove" => app.remove(&arg).map(|_| json!({"ok": true})),
        _ => Err(anyhow::anyhow!("unknown command")),
    };
    let answer = answer.unwrap_or_else(|e| json!({"error": format!("{e:#}")}));
    w.write_all(format!("{answer}\n").as_bytes()).await?;
    Ok(())
}

async fn daemon() -> Result<()> {
    let dir = home();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let sock = dir.join("socket");
    if UnixStream::connect(&sock).await.is_ok() {
        bail!("already running");
    }
    let _ = std::fs::remove_file(&sock);
    let app = sync::App::start(dir).await?;
    let listen = UnixListener::bind(&sock)?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            s = listen.accept() => { let app = app.clone(); tokio::spawn(async move { let _ = client(app, s?.0).await; anyhow::Ok(()) }); }
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    app.save_late();
    let _ = std::fs::remove_file(&sock);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), app.ep.close()).await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let arg = a.get(1).cloned().unwrap_or_default();
    match a.first().map(String::as_str) {
        Some("daemon") => daemon().await?,
        Some("invite") => println!("{}", ask(json!({"cmd": "invite"})).await?["code"].as_str().unwrap_or("")),
        Some("join") => println!("Connected with {}", ask(json!({"cmd": "join", "arg": arg})).await?["name"].as_str().unwrap_or("")),
        Some("status") => println!("{:#}", ask(json!({"cmd": "status"})).await?),
        Some(c @ ("folder" | "name" | "remove")) => {
            let arg = if c == "folder" { std::path::absolute(&arg)?.to_string_lossy().into_owned() } else { arg };
            ask(json!({"cmd": c, "arg": arg})).await?;
            println!("Done");
        }
        _ => println!("{HELP}"),
    }
    Ok(())
}

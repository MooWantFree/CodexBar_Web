//! Coalesce a burst without dropping the last write. Overflow, moves and a
//! restarted watcher all request a directory comparison instead of a tail scan.
use crate::service::{blocking, State};
use notify::{EventKind, RecursiveMode, Watcher};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};

enum Change {
    Paths(Vec<PathBuf>),
    Full,
    Restart,
}
fn subscribe(
    home: &Path,
    tx: mpsc::Sender<Change>,
    overflow: Arc<AtomicBool>,
) -> notify::Result<notify::RecommendedWatcher> {
    let root = home.to_owned();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let change = match event {
            Err(_) => Change::Restart,
            Ok(ev) if ev.need_rescan() => Change::Full,
            Ok(ev) => {
                if matches!(ev.kind, EventKind::Access(_)) {
                    return;
                }
                let mut paths = Vec::new();
                let mut whole = false;
                for p in ev.paths {
                    if p == root {
                        whole = true;
                        break;
                    }
                    let Ok(rel) = p.strip_prefix(&root) else {
                        continue;
                    };
                    if !matches!(
                        rel.iter().next().and_then(|v| v.to_str()),
                        Some("sessions" | "archived_sessions")
                    ) {
                        continue;
                    }
                    if matches!(
                        ev.kind,
                        EventKind::Remove(_)
                            | EventKind::Modify(notify::event::ModifyKind::Name(_))
                    ) || matches!(ev.kind, EventKind::Create(_)) && p.is_dir()
                    {
                        whole = true;
                        break;
                    }
                    if p.extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("jsonl"))
                    {
                        paths.push(p)
                    }
                }
                if whole {
                    Change::Full
                } else if paths.is_empty() {
                    return;
                } else {
                    Change::Paths(paths)
                }
            }
        };
        if tx.try_send(change).is_err() {
            overflow.store(true, Ordering::Release)
        }
    })?;
    watcher.watch(home, RecursiveMode::Recursive)?;
    Ok(watcher)
}
async fn ingest(s: &State, home: &Path, paths: Option<Vec<PathBuf>>) -> bool {
    let state = s.clone();
    let root = home.to_owned();
    match blocking(move || state.run_scan(true, Some(&root), paths.as_deref())).await {
        Ok(v) => v["retry_required"] == true,
        Err(e) => {
            eprintln!("Watch scan failed: {e}");
            true
        }
    }
}
pub async fn run(
    state: State,
    mut selected: watch::Receiver<PathBuf>,
    ready: tokio::sync::oneshot::Sender<()>,
) {
    let mut first = Some(ready);
    loop {
        let home = selected.borrow_and_update().clone();
        let (tx, mut events) = mpsc::channel(512);
        let overflow = Arc::new(AtomicBool::new(false));
        let Ok(_watch) = subscribe(&home, tx, overflow.clone()) else {
            if let Some(ready) = first.take() {
                let _ = ready.send(());
            }
            tokio::select! {
                _=tokio::time::sleep(Duration::from_secs(5))=>{},
                changed=selected.changed()=>if changed.is_err(){return}
            }
            continue;
        };
        // Register before the catch-up pass to close the subscribe/scan race.
        if let Some(ready) = first.take() {
            let _ = ready.send(());
        } else if ingest(&state, &home, None).await {
            ingest(&state, &home, None).await;
        }
        let mut pulse = tokio::time::interval(Duration::from_secs(3));
        loop {
            let first = tokio::select! {
                c=selected.changed()=>{if c.is_err(){return} break},
                _=pulse.tick()=>{if !home.is_dir(){break}continue},
                change=events.recv()=>match change{Some(c)=>c,None=>break}
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            let mut full = overflow.swap(false, Ordering::AcqRel);
            let mut paths = BTreeSet::new();
            let mut restart = false;
            for change in std::iter::once(first)
                .chain(std::iter::from_fn(|| events.try_recv().ok()).take(512))
            {
                match change {
                    Change::Restart => restart = true,
                    Change::Full => full = true,
                    Change::Paths(p) => paths.extend(p),
                }
            }
            if restart {
                break;
            }
            let scoped = (!full).then(|| paths.into_iter().collect());
            if ingest(&state, &home, scoped).await {
                tokio::time::sleep(Duration::from_millis(200)).await;
                ingest(&state, &home, None).await;
            }
        }
    }
}

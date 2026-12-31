use crate::store::{Catalog, Project};
use howmanylines::{catalog::Program, scan_if_changed};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub type Shared = Arc<Mutex<Catalog>>;
const DAY: u64 = 86400;
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// A slot is a UTC calendar day (Sunday for weekly jobs). Do not start a
// previous night's backlog on a daytime restart. Queue the full batch up
// front so a long scan cannot push the weekly job outside its start window.
fn slot(class: &str, time: u64) -> Option<u64> {
    let day = time / DAY;
    let hour = time % DAY / 3600;
    match class {
        "daily" if (2..6).contains(&hour) => Some(day),
        "weekly" if (day + 4) % 7 == 0 && (2..6).contains(&hour) => Some(day),
        _ => None,
    }
}

fn update(
    db: &Shared,
    root: &Path,
    programs: &Arc<Mutex<Vec<Program>>>,
    p: &Program,
) -> io::Result<()> {
    let (head, history) = {
        let cache = db.lock().unwrap();
        let item = &cache.projects[&p.name];
        (item.head.clone(), item.history.clone())
    };
    if let Some(json) = scan_if_changed(
        &p.name,
        p.mirror.as_deref().unwrap_or(&p.url),
        head.as_deref(),
    )? {
        let next = Project::save(root, p, &json, &history)?;
        let programs = programs.lock().unwrap();
        let mut cache = db.lock().unwrap();
        cache.projects.insert(p.name.clone(), next);
        cache.refresh(&programs);
        eprintln!("{}: stored snapshot", p.name);
    }
    Ok(())
}

/// Scan one freshly approved program right away.
pub fn update_one(db: &Shared, root: &Path, programs: &Arc<Mutex<Vec<Program>>>, p: &Program) {
    if let Err(err) = update(db, root, programs, p) {
        eprintln!("{}: {err}", p.name);
    }
}

pub fn start(db: Shared, root: PathBuf, programs: Arc<Mutex<Vec<Program>>>) {
    for small in [true, false] {
        let (db, root, programs) = (db.clone(), root.clone(), programs.clone());
        thread::spawn(move || {
            let mut last: Vec<Option<u64>> = Vec::new();
            loop {
                let time = now();
                // Re-read the catalog each cycle so approved suggestions join
                // the schedule without a restart.
                let current = programs.lock().unwrap().clone();
                last.resize(current.len(), None);
                for (i, p) in current.iter().enumerate() {
                    if (p.update == "commit") != small {
                        continue;
                    }
                    if !small {
                        let Some(day) = slot(&p.update, time) else {
                            continue;
                        };
                        if last[i] == Some(day) {
                            continue;
                        }
                        last[i] = Some(day);
                    }
                    if let Err(err) = update(&db, &root, &programs, p) {
                        eprintln!("{}: {err}", p.name);
                    }
                }
                let wake = if small {
                    time + 5400
                } else {
                    (now() / 3600 + 1) * 3600
                };
                thread::sleep(Duration::from_secs(wake.saturating_sub(now()).max(1)));
            }
        });
    }
}

#[test]
fn night_and_sunday_boundaries() {
    assert_eq!(slot("daily", 7199), None);
    assert_eq!(slot("daily", 7200), Some(0));
    assert_eq!(slot("daily", 21600), None);
    assert_eq!(slot("weekly", 2 * DAY + 10800), None);
    assert_eq!(slot("weekly", 3 * DAY + 7199), None);
    assert_eq!(slot("weekly", 3 * DAY + 7200), Some(3));
    assert_eq!(slot("weekly", 10 * DAY + 10800), Some(10));
}

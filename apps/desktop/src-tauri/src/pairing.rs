//! QR pairing from the Connection page (see tpl-pairing): "Pair a phone" shows a code, a thread watches adb's mDNS
//! list for the phone that scans it and runs `adb pair`, and the page shows how it went. Replaces typing
//! `adb pair` in a terminal during setup.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tpl_pairing::{Session, Status};

use crate::adb::Adb;

struct Shown {
    session: Session,
    svg: String,
}

static NOW: Mutex<Option<Shown>> = Mutex::new(None);
/// Bumped on every start and cancel, so an older attempt's thread stops instead of writing over a newer one.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Shows a new code and starts watching for the phone. Without adb there is nothing to pair with: the page already
/// says "adb isn't installed".
pub fn start(adb: Option<&'static Adb>) {
    let Some(adb) = adb else { return };
    let mut random = [0u8; 20];
    if getrandom::fill(&mut random).is_err() {
        crate::log::line("pairing: no random numbers from the operating system; not showing a code");
        return;
    }
    let session = Session::new(&random, Instant::now());
    let svg = session.qr_svg();
    let gen = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    *NOW.lock().unwrap() = Some(Shown { session, svg });
    crate::log::line("pairing: showing a QR code");
    thread::Builder::new()
        .name("tpl-pair".into())
        .spawn(move || watch(adb, gen))
        .expect("pairing thread");
}

/// Hides the code and stops watching.
pub fn cancel() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    *NOW.lock().unwrap() = None;
}

fn watch(adb: &Adb, gen: u64) {
    loop {
        thread::sleep(Duration::from_secs(1));
        if GENERATION.load(Ordering::SeqCst) != gen {
            return;
        }
        let services = adb.run(&["mdns", "services"]).unwrap_or_default();
        let args = {
            let mut now = NOW.lock().unwrap();
            let Some(shown) = now.as_mut() else { return };
            let args = shown.session.poll(Instant::now(), &services);
            if shown.session.status().done() {
                crate::log::line("pairing: the code expired");
                return;
            }
            args
        };
        let Some(args) = args else { continue };
        crate::log::line("pairing: the phone scanned the code; running adb pair");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = adb.run(&refs);
        if GENERATION.load(Ordering::SeqCst) != gen {
            return;
        }
        if let Some(shown) = NOW.lock().unwrap().as_mut() {
            shown.session.paired(result.as_deref().map_err(String::as_str));
            // The status says what happened without the address, the code or adb's own words.
            crate::log::line(format!("pairing: {}", shown.session.status().text()));
        }
        return;
    }
}

/// What the Connection page shows, or null when no code is up.
pub fn view() -> Value {
    match NOW.lock().unwrap().as_ref() {
        None => Value::Null,
        Some(s) => {
            let status = s.session.status();
            json!({
                "svg": if *status == Status::Waiting { s.svg.as_str() } else { "" },
                "text": status.text(),
                "done": status.done(),
                "ok": *status == Status::Paired,
            })
        }
    }
}

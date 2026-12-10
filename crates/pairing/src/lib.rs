//! Pairing a phone for wireless debugging from the app, by QR code, so setup no longer needs `adb pair` typed into
//! a terminal. This is the flow Android Studio uses, driven through the adb command line:
//!
//! 1. The PC makes a one-off service name and password and shows them as a QR code:
//!    `WIFI:T:ADB;S:<name>;P:<password>;;`.
//! 2. On the phone: Developer options → Wireless debugging → **Pair device with QR code**, and scan it. The phone
//!    then advertises `_adb-tls-pairing._tcp` over mDNS under that name.
//! 3. The PC sees it in `adb mdns services` and runs `adb pair <ip:port> <password>`. Once paired, the phone's
//!    `_adb-tls-connect._tcp` service is connected to by adb itself, as today.
//!
//! No I/O here: the desktop runs adb and feeds the output in, so all of this is tested on Linux.
//!
//! Requirements, from adb's documentation: Android 11+, platform-tools 30+ (adb's built-in mDNS, so no Bonjour on
//! Windows), and the phone and PC on the same network with mDNS (UDP 5353) allowed between them.

use std::time::{Duration, Instant};

/// How long a QR code stays valid. Android Studio's lasts about as long; after this a new one is made.
pub const LIFETIME: Duration = Duration::from_secs(120);

/// Prefix of the service name, so it is recognisable in `adb mdns services`.
const PREFIX: &str = "sidemic-";
const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// Where a pairing has got to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The QR code is showing; the phone hasn't scanned it yet.
    Waiting,
    /// The phone scanned it and `adb pair` is running against this address.
    Pairing(String),
    /// Paired. adb connects to the phone by itself from here.
    Paired,
    /// `adb pair` failed; the text is for the person (a new code is needed).
    Failed(String),
    /// Nobody scanned it in time.
    Expired,
}

impl Status {
    /// Whether this pairing has finished, one way or another.
    pub fn done(&self) -> bool {
        matches!(self, Status::Paired | Status::Failed(_) | Status::Expired)
    }

    /// One line for the Connection page.
    pub fn text(&self) -> String {
        match self {
            Status::Waiting => "On your phone: Developer options › Wireless debugging › Pair device with QR code, then scan this. Same Wi-Fi as this laptop.".into(),
            Status::Pairing(_) => "Phone found; pairing…".into(),
            Status::Paired => "Paired. Sidemic connects to the phone by itself from now on.".into(),
            Status::Failed(why) => format!("Pairing didn't work: {why}. Try again with a new code."),
            Status::Expired => "The code expired before the phone scanned it. Try again for a new one.".into(),
        }
    }
}

/// One QR pairing attempt.
pub struct Session {
    name: String,
    password: String,
    started: Instant,
    status: Status,
}

/// Maps random bytes onto the alphabet (32 letters, so each byte's low 5 bits; no ambiguous l/o/0/1).
fn word(bytes: &[u8]) -> String {
    bytes.iter().map(|b| ALPHABET[(*b & 31) as usize] as char).collect()
}

impl Session {
    /// A new attempt. `random` must come from the operating system's generator: the first 10 bytes make the
    /// service name, the last 10 the password (50 bits each).
    pub fn new(random: &[u8; 20], now: Instant) -> Session {
        Session { name: format!("{PREFIX}{}", word(&random[..10])), password: word(&random[10..]), started: now, status: Status::Waiting }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// What the QR code says. Name and password are lowercase letters and digits only, so nothing needs escaping
    /// in the `WIFI:` format.
    pub fn qr_text(&self) -> String {
        format!("WIFI:T:ADB;S:{};P:{};;", self.name, self.password)
    }

    /// The QR code as an SVG, black on white with a quiet zone (it must stay dark-on-light to scan in dark mode).
    pub fn qr_svg(&self) -> String {
        qr_svg(&self.qr_text())
    }

    /// Feeds the output of `adb mdns services`. Returns the arguments for `adb` when the phone has scanned the code
    /// and it is time to pair (once per attempt); expires the attempt after [`LIFETIME`].
    pub fn poll(&mut self, now: Instant, mdns_services: &str) -> Option<Vec<String>> {
        if self.status != Status::Waiting {
            return None;
        }
        if let Some(addr) = pairing_address(mdns_services, &self.name) {
            self.status = Status::Pairing(addr.clone());
            return Some(vec!["pair".into(), addr, self.password.clone()]);
        }
        if now.duration_since(self.started) > LIFETIME {
            self.status = Status::Expired;
        }
        None
    }

    /// Feeds what `adb pair` printed (stdout on success, stderr as the error).
    pub fn paired(&mut self, result: Result<&str, &str>) {
        if !matches!(self.status, Status::Pairing(_)) {
            return;
        }
        self.status = match result {
            Ok(out) if out.contains("Successfully paired") => Status::Paired,
            Ok(out) | Err(out) => Status::Failed(failure_reason(out)),
        };
    }
}

/// The address the phone advertises for pairing under `name`, from `adb mdns services` (one service per line:
/// instance, service type and ip:port, separated by tabs; header lines have no tabs and are skipped).
pub fn pairing_address(mdns_services: &str, name: &str) -> Option<String> {
    mdns_services.lines().find_map(|l| {
        let mut f = l.split('\t');
        let (instance, service, addr) = (f.next()?.trim(), f.next()?.trim(), f.next()?.trim());
        (instance == name && service.starts_with("_adb-tls-pairing") && addr.contains(':')).then(|| addr.to_owned())
    })
}

/// A short reason from `adb pair`'s output, without addresses or names.
fn failure_reason(out: &str) -> String {
    let o = out.to_ascii_lowercase();
    if o.contains("wrong password") {
        "the phone didn't accept the code".into()
    } else if o.contains("unable to start pairing") || o.contains("connection refused") || o.contains("timed out") {
        "the phone couldn't be reached (is it on the same Wi-Fi?)".into()
    } else {
        "adb couldn't finish pairing".into()
    }
}

/// `text` as a QR code SVG (error correction M, 4-module quiet zone).
pub fn qr_svg(text: &str) -> String {
    use qrcode::render::svg;
    use qrcode::{EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).expect("a short ASCII string fits a QR code");
    code.render::<svg::Color>().min_dimensions(200, 200).quiet_zone(true).dark_color(svg::Color("#000")).light_color(svg::Color("#fff")).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (Session, Instant) {
        let t0 = Instant::now();
        let mut r = [0u8; 20];
        for (i, b) in r.iter_mut().enumerate() {
            *b = (i * 37 + 11) as u8;
        }
        (Session::new(&r, t0), t0)
    }

    #[test]
    fn the_qr_text_is_the_wifi_adb_format_with_plain_characters() {
        let (s, _) = session();
        let t = s.qr_text();
        assert!(t.starts_with("WIFI:T:ADB;S:sidemic-") && t.ends_with(";;"), "{t}");
        let (name, rest) = t["WIFI:T:ADB;S:".len()..].split_once(";P:").unwrap();
        let password = rest.trim_end_matches(";;");
        assert_eq!(name, s.name());
        assert_eq!(password.len(), 10);
        assert!(name.chars().chain(password.chars()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert!(!name.contains(password), "name and password come from different bytes");
    }

    #[test]
    fn different_random_bytes_give_different_codes() {
        let t0 = Instant::now();
        let a = Session::new(&[1; 20], t0);
        let b = Session::new(&[2; 20], t0);
        assert_ne!(a.qr_text(), b.qr_text());
    }

    #[test]
    fn the_code_decodes_back_to_the_pairing_text() {
        let (s, _) = session();
        let code = qrcode::QrCode::with_error_correction_level(s.qr_text().as_bytes(), qrcode::EcLevel::M).unwrap();
        let (w, scale, quiet) = (code.width(), 4usize, 4usize);
        let size = (w + 2 * quiet) * scale;
        let colors = code.to_colors();
        let mut img = rqrr::PreparedImage::prepare_from_greyscale(size, size, |x, y| {
            let (mx, my) = ((x / scale) as isize - quiet as isize, (y / scale) as isize - quiet as isize);
            let dark = mx >= 0 && my >= 0 && (mx as usize) < w && (my as usize) < w && colors[my as usize * w + mx as usize] == qrcode::Color::Dark;
            if dark { 0 } else { 255 }
        });
        let grids = img.detect_grids();
        assert_eq!(grids.len(), 1);
        let (_, text) = grids[0].decode().unwrap();
        assert_eq!(text, s.qr_text());
    }

    #[test]
    fn the_svg_is_a_qr_code() {
        let (s, _) = session();
        let svg = s.qr_svg();
        assert!(svg.contains("<svg") && svg.contains("#000") && svg.contains("#fff"));
        assert!(!svg.contains(s.qr_text().as_str()), "the code is drawn, not written into the page as text");
    }

    const MDNS: &str = "List of discovered mdns services\n\
        adb-S24FAKESN01-Xy12Zq\t_adb-tls-connect._tcp\t192.0.2.7:37001\n\
        sidemic-otherattempt\t_adb-tls-pairing._tcp\t192.0.2.9:40111\n";

    #[test]
    fn it_pairs_only_with_the_phone_that_scanned_this_code() {
        let (mut s, t0) = session();
        // Someone else's pairing advert, and a connect service: not ours.
        assert_eq!(s.poll(t0, MDNS), None);
        assert_eq!(s.status(), &Status::Waiting);
        let ours = format!("{MDNS}{}\t_adb-tls-pairing._tcp.\t192.0.2.7:38765\n", s.name());
        let args = s.poll(t0 + Duration::from_secs(5), &ours).unwrap();
        assert_eq!(args[..2], ["pair".to_string(), "192.0.2.7:38765".to_string()]);
        assert_eq!(args[2].len(), 10);
        assert_eq!(s.status(), &Status::Pairing("192.0.2.7:38765".into()));
        // Once only.
        assert_eq!(s.poll(t0 + Duration::from_secs(6), &ours), None);
        s.paired(Ok("Successfully paired to 192.0.2.7:38765 [guid=adb-S24FAKESN01-Xy12Zq]\n"));
        assert_eq!(s.status(), &Status::Paired);
        assert!(s.status().done());
    }

    #[test]
    fn a_wrong_code_or_an_unreachable_phone_is_said_plainly() {
        for (out, says) in [
            (Err("Failed: Wrong password or connection was dropped."), "didn't accept"),
            (Ok("Failed: Unable to start pairing client.\n"), "couldn't be reached"),
            (Err("error: protocol fault"), "couldn't finish"),
        ] {
            let (mut s, t0) = session();
            let ours = format!("{}\t_adb-tls-pairing._tcp\t192.0.2.7:38765\n", s.name());
            s.poll(t0, &ours).unwrap();
            s.paired(out);
            let Status::Failed(why) = s.status().clone() else { panic!("{:?}", s.status()) };
            assert!(why.contains(says), "{why}");
            assert!(!s.status().text().contains("192.0.2"), "no addresses in the UI text");
        }
    }

    #[test]
    fn an_unscanned_code_expires() {
        let (mut s, t0) = session();
        assert_eq!(s.poll(t0 + LIFETIME - Duration::from_secs(1), ""), None);
        assert_eq!(s.status(), &Status::Waiting);
        assert_eq!(s.poll(t0 + LIFETIME + Duration::from_secs(1), "List of discovered mdns services\n"), None);
        assert_eq!(s.status(), &Status::Expired);
        // A late scan no longer pairs.
        let ours = format!("{}\t_adb-tls-pairing._tcp\t192.0.2.7:38765\n", s.name());
        assert_eq!(s.poll(t0 + LIFETIME * 2, &ours), None);
    }

    #[test]
    fn a_result_without_a_pairing_is_ignored() {
        let (mut s, _) = session();
        s.paired(Ok("Successfully paired to 192.0.2.7:1"));
        assert_eq!(s.status(), &Status::Waiting);
    }

    #[test]
    fn windows_line_endings_and_spaces_parse() {
        let out = "List of discovered mdns services\r\nsidemic-abc\t_adb-tls-pairing._tcp\t192.0.2.7:38765\r\n";
        assert_eq!(pairing_address(out, "sidemic-abc").as_deref(), Some("192.0.2.7:38765"));
        assert_eq!(pairing_address(out, "sidemic-ab"), None);
    }
}

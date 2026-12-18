# Changelog

All notable changes to Sidemic. Dates are in Singapore time. The installer isn't code-signed yet; each release
lists its SHA-256.

## [Unreleased]

Planned (see the README's Roadmap): a code-signed installer, a home-screen control panel on the phone, an
optional companion app, a Bluetooth-tethering fallback and reverse audio.

## [1.1.0] - 2026-12-18

The first tagged 1.x release. It carries 1.0.0 and 1.0.1 below (never tagged on their own), the new playout
buffer, QR pairing, and a tray that shows which mic Windows apps are hearing.

### Added
- **The tray icon shows the mic source**: Phone, Laptop, Off, Paused, or Problem (red) when VB-CABLE is missing.
  The tooltip says which and why.
- **A toast when an app is listening and the mic moves** between the phone and the laptop, at most one every
  10 seconds. Turning the mic off or pausing makes no toast.
- **Pair a phone by QR code** from the Connection page, instead of typing `adb pair` (`crates/pairing`). The code
  lasts 2 minutes; the page says whether it paired, the code was refused, or the phone couldn't be reached.
- `TPL_CABLE_MS` (10 to 80, default 40): the cable's own queue, for latency A/B tests.

### Changed
- **The phone mic's playout buffer** (`crates/playout`) steers the queue's low point to 20 ms by resampling up to
  0.5 % (2 % while far above), and catches up by dropping near-silent 2 ms blocks between words. It replaces
  skipping one sample in 200, which clicked, never slowed down for a slow phone clock, and left a queue up to twice
  the target alone. On the recorded POCO arrivals: screen-on median queue 60 → 41 ms with no gaps (50 ms short
  before); screen off 392 → 209 ms.
- **The flyout says what apps hear**: "Apps hear: CABLE Output (Sidemic) · now: <state>". When Windows' default
  mic, or its default communications mic, isn't CABLE Output, it warns "Windows apps may be using <device>, not
  Sidemic." and offers a **Use Sidemic for all apps** button. Sidemic changes the default only when you press it.

## [1.0.1] - 2026-11-13

A security fix: the phone's mic and control sockets now ask for a per-session key. Nothing else changes.

### Security
- **The phone's mic and control sockets are locked with a per-session key.** In 1.0.0 and earlier, any program
  on the PC (run by any user of it) could connect to the forwarded mic port and record from the phone, or send
  the control port play/pause and volume commands (1.0.0's Known limits). Now Sidemic makes a fresh 32-byte
  random key each time it starts the phone server and hands it over through the `adb shell` session's standard
  input: never a command line, a file or a log. Every connection must prove the key (HMAC-SHA-256 over a
  challenge from each side, checked in constant time) and the phone proves it back, before any audio or control
  message flows. A connection that doesn't is closed, within 3 seconds if it says nothing, and **the phone's mic
  is never opened for it**.
- This does not stop a program that can use adb on the PC: adb gives its callers a shell on the phone, whatever
  Sidemic does. SECURITY.md says what the key stops and what it can't.

### Changed
- The phone server's `stream` and `serve` modes exit unless they are given a session key on standard input.
  To record by hand without the desktop app, use `mode=record`.
- When the control socket hasn't completed the handshake after about 20 seconds of trying, the desktop restarts
  the phone server and says so in the log. (Before, only a refused TCP connection led to a restart.)
- Lines from the phone that go into the desktop's log have any run of 64 or more hex digits replaced, in case a
  key is ever echoed back.

### Added
- A `tpl-auth` crate with the PC's half of the handshake, and tests that run it against the phone's own Java
  classes over a loopback socket: a connection that proves nothing, a wrong key, the other socket's proof and a
  replayed proof are all refused, and no log line contains the key. CI runs them on Windows and Linux.

### Known limits
- A program that can use adb on the PC can still reach the phone, and a flood of connections can still cost you
  the phone mic for a while (Sidemic falls back to the laptop mic). See SECURITY.md.

## [1.0.0] - 2026-11-12

The first stable release: the 0.1.0 app with the first-run and failure paths fixed, built by CI from a clean
checkout, and documented without the pre-release caveats.

### Added
- **CI builds what the installer ships, from a clean checkout:** the phone server (javac + d8 against Android
  36), the phone's voice chain (arm64 `.so`, cargo-ndk) and the Windows NSIS installer with its SHA-256.
  The 0.1.0 installer was built by hand.
- **CI runs the voice chain's tests** on Linux, including the DeepFilterNet strength test that only runs in
  release. Smart auto and the desktop's unit tests still run on Windows.
- **Release drafts:** pushing a `v*` tag opens a draft GitHub release with the installer, its SHA-256 and this
  file's section for that version. A maintainer publishes it by hand; CI never publishes.
- A **versions check** fails CI when `Cargo.toml`, `tauri.conf.json` and this file's newest release disagree.
- **SECURITY.md:** how to report a problem privately, and what Sidemic can reach and trusts, including that the
  phone's two sockets aren't authenticated yet (see Known limits).
- CONTRIBUTING: how to run every test suite, and the release steps. The screenshot renderer runs on Linux
  and macOS too.

### Fixed
- **"adb isn't installed" can show.** adb discovery always "found" a bare `adb.exe`, so a PC without adb was
  told to tap Wireless debugging. adb installed while Sidemic runs is now found within 5 s, including winget's
  platform-tools package and Android Studio's SDK, which a tray app's start-up PATH doesn't reach.
- **A missing VB-CABLE is shown** in the flyout and on the Home page, instead of the mic silently staying off.
- **The laptop-mic fallback** uses Windows' default mic (not the first one listed, which could be Stereo Mix or
  a virtual mic), reopens it when it stops (a headset unplugged), and no longer re-scans devices every 5 ms on
  a PC with no mic.
- **A stalled phone stream** (Wi-Fi gone before adb notices) falls back to the laptop mic after 2 s instead of
  sending silence; a dropped stream is reconnected after 1 s rather than immediately.
- **The phone server survives a refused mic.** An exception while opening the mic used to end the whole server,
  which the laptop restarted into the same crash; now that client is closed and media, battery and volume keep
  working. A phone that won't hand over its wallpaper no longer stops those updates either.
- **Settings, Smart auto's memory and the phone list are saved whole or not at all**, so a crash mid-save can't
  reset learned rules or switch autostart back on.

### Changed
- The README, CONTRIBUTING and this file no longer call Sidemic pre-release. The Quick start points at the
  installer on the Releases page. The companion app moves to after 1.0; a code-signed installer stays on the
  roadmap.
- Crate descriptions say Sidemic, not TRUE Phone Link; `tpl-voice` and `tpl-desktop` can't be published to
  crates.io by accident.

### Known limits
- **The phone's mic and control sockets don't authenticate the other end.** adb forwards them to loopback ports
  on the PC, and the phone starts its mic for whoever connects, so any program on the PC can record from the
  phone while the server runs. SECURITY.md says what to do on a shared PC; a fix is planned (see Unreleased).
- Echo left after cancellation is above its target (README, Known limits). Tested on two phones and one laptop.
- The installer isn't code-signed: SmartScreen warns, and the release page gives the SHA-256 to check.

## [0.1.0] - 2026-11-11

The first tagged version: the app as it has run on the author's laptop since 27 Oct 2026, plus the fixes below.

### Added
- **Voice cleaning strength** setting (default Medium: DeepFilterNet at 18 dB) and a gentler leveller, so the
  default keeps the voice's highs.
- **A free-port fallback:** when ports 27183/27184 cannot be bound, the desktop asks adb for a free port and uses it.

### Changed
- `tpl-voice` is a normal dependency of the desktop app, not a dev-dependency.
- The licence file is plain MIT, so GitHub detects it. The two scrcpy-derived files stay Apache-2.0, as their
  headers and NOTICE say.

## Earlier work (untagged, Oct to Nov 2026)

- **11 Nov:** prepared for publishing. Device data scrubbed, screenshots re-rendered, CI added, personal
  names neutralised, MIT licence with the scrcpy files under Apache-2.0.
- **31 Oct:** echo simulation in harsher rooms; Bluetooth hand-off follow-ups.
- **26–27 Oct:** echo cancelling hardened (supervised AEC3 with backoff restarts), a tested Bluetooth state machine,
  tray phone switching, never treating an emulator as a phone, and the rename to Sidemic.
- **21 Oct:** echo cancelling for the phone mic (AEC3 against a loopback of the default speaker).
- **17 Oct:** works with more than one Android phone, mic queue sized to the link, watchdog for a stuck UI thread,
  the link protocol spec and a companion-app spike.
- **15–16 Oct:** Pause/Resume, one-click Undo, a week-long live run, and the efficiency pass from about 800 MB and
  a busy core down to about 9 MB idle.

[Unreleased]: https://github.com/Sohwhat6420/sidemic/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/Sohwhat6420/sidemic/releases/tag/v1.1.0
[1.0.1]: https://github.com/Sohwhat6420/sidemic/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/Sohwhat6420/sidemic/compare/v0.1.0...v1.0.0
[0.1.0]: https://github.com/Sohwhat6420/sidemic/releases/tag/v0.1.0

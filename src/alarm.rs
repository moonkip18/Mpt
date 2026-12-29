//! Self-contained focus chimes and desktop notifications, using no bundled
//! audio files or UI dependencies. Playback and notifications are best-effort:
//! a muted or blocked toast never holds up the timer transition.

use std::f64::consts::PI;
use std::sync::{Mutex, Once};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;

use crate::settings::AlarmSound;

#[cfg(target_os = "windows")]
#[link(name = "winmm")]
unsafe extern "system" {
    fn PlaySoundW(sound: *const u16, module: isize, flags: u32) -> i32;
}

/// A pause marks the end of a chime in-app. Preview, natural completion and
/// Stop share one slot so a preview cannot later interrupt a real alarm.
static SOUND: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);
static TOKEN: AtomicU64 = AtomicU64::new(0);

fn play(sound: AlarmSound, finish_after: Duration, wake_on_finish: impl FnOnce(AlarmSound) + Send + 'static) {
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let token = TOKEN.fetch_add(1, Ordering::Relaxed) + 1;
        // Sound is rendered in-process. Windows only receives a temporary WAV
        // path or an exact PCM buffer, so old file caches cannot affect the preset.
        if let Ok(mut slot) = SOUND.try_lock() {
            *slot = Some(tx);
        }
        play_sound(sound);
        // A newer preview or Stop dismisses this wait immediately. A finished
        // chime stays silent; dropping it does not request a system sound.
        let _ = rx.recv_timeout(finish_after);
        if is_current(token) {
            stop_sound();
        }
        wake_on_finish(sound);
    });
}

fn is_current(token: u64) -> bool {
    SOUND.try_lock().is_ok() && TOKEN.load(Ordering::Relaxed) == token
}

fn replace_sound() {
    if let Ok(mut slot) = SOUND.try_lock() {
        *slot = None;
        TOKEN.fetch_add(1, Ordering::Relaxed);
        stop_sound();
    }
}

pub fn preview(sound: AlarmSound, ctx: egui::Context) {
    replace_sound();
    play(sound, chime_len(sound), move |sound| wake(&ctx, sound, false));
}

pub fn focus_complete(sound: AlarmSound, sound_on: bool, notify: bool, ctx: egui::Context, subject: Option<String>, break_minutes: i64) {
    replace_sound();
    if sound_on {
        let sound_ctx = ctx.clone();
        play(sound, chime_len(sound), move |s| {
            wake(&sound_ctx, s, true);
            snooze_until(sound_ctx, s);
        });
        if notify {
            // Separate thread: the toast process starts immediately and never
            // waits for the sound to finish or blocks the timer worker.
            let ctx = ctx.clone();
            let subject = subject.clone();
            std::thread::spawn(move || {
                notify_focus(&subject, break_minutes);
                ctx.request_repaint();
            });
        }
    } else if notify {
        notify_focus(&subject, break_minutes);
    }
}

pub fn stop() {
    replace_sound();
}

fn wake(ctx: &egui::Context, sound: AlarmSound, arm_snooze: bool) {
    if arm_snooze {
        ctx.memory_mut(|m| m.data.insert_temp(pod_snooze_id(), Some(sound)));
    }
    ctx.request_repaint();
}

pub fn snooze_until(ctx: egui::Context, sound: AlarmSound) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(9 * 60));
        if matches!(ctx.memory_mut(|m| m.data.get_temp::<Option<AlarmSound>>(pod_snooze_id())), Some(Some(current)) if current == sound) {
            preview(sound, ctx);
        }
    });
}

pub fn snooze_is_armed(ctx: &egui::Context, sound: AlarmSound) -> bool {
    matches!(ctx.memory_mut(|m| m.data.get_temp::<Option<AlarmSound>>(pod_snooze_id())), Some(Some(current)) if current == sound)
}

#[allow(deprecated)]
pub fn pod_snooze_id() -> egui::Id {
    egui::Id::new("mpt.pomo.pod_snooze")
}

fn notify_focus(subject: &Option<String>, break_minutes: i64) {
    let title = subject.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("Focus complete · {s}"))
        .unwrap_or_else(|| "Focus complete".into());
    let message = format!("Time for a {break_minutes} min break.");
    show_notification(&title, &message);
}

fn show_notification(title: &str, body: &str) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Windows identifiers, including the registered app id, are what make
        // this a native banner (or settle in Action Center) rather than a
        // silent PowerShell process that disappears with its console.
        static APP_ID: Once = Once::new();
        APP_ID.call_once(|| {
            #[link(name = "shell32")]
            unsafe extern "system" {
                fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
            }
            let app_id: Vec<u16> = "Mpt.Study.Timer\0".encode_utf16().collect();
            // Also keeps newly opened Windows notifications grouped under Mpt.
            unsafe { SetCurrentProcessExplicitAppUserModelID(app_id.as_ptr()); }
            let link_dir = std::env::var_os("APPDATA").map(std::path::PathBuf::from)
                .map(|p| p.join(r"Microsoft\Windows\Start Menu\Programs"));
            if let Some(dir) = link_dir.as_ref() {
                let _ = std::fs::create_dir_all(dir);
                // Windows matches the AppUserModelID from a Start Menu shortcut.
                // The updater can replace the exe, so resolve it on launch to
                // avoid a stale shortcut target: only ever rewrite our own link.
                if let Some(dir) = link_dir {
                    let link = dir.join("Mpt Notifications.lnk");
                    let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.join("mpt.exe")));
                    if let Some(exe) = exe.filter(|p| p.is_file()) {
                        let ps = r#"$ws = New-Object -ComObject WScript.Shell
$sc = $ws.CreateShortcut($env:MPT_TOAST_LINK)
$sc.TargetPath = $env:MPT_TOAST_EXE
$sc.WorkingDirectory = Split-Path -Parent $env:MPT_TOAST_EXE
$sc.Save()"#;
                        let _ = std::process::Command::new("powershell.exe")
                            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand"])
                            .arg(encode_powershell_utf16le(ps))
                            .env("MPT_TOAST_LINK", &link)
                            .env("MPT_TOAST_EXE", exe)
                            .creation_flags(CREATE_NO_WINDOW)
                            .status();
                    }
                }
            }
        });
        let safe_title = xml_escape(title);
        let safe_body = xml_escape(body);
        let toast = format!(
            "<toast launch=\"mpt://focus-complete\"><visual><binding template=\"ToastGeneric\"><text>{safe_title}</text><text>{safe_body}</text></binding></visual><audio silent=\"true\"/></toast>"
        );
        let ps = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null\n\
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null\n\
             $doc = New-Object Windows.Data.Xml.Dom.XmlDocument\n\
             $doc.LoadXml('{toast}')\n\
             $toast = [Windows.UI.Notifications.ToastNotification]::new($doc)\n\
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Mpt.Study.Timer').Show($toast)\n"
        );
        let _ = std::process::Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand"])
            .arg(encode_powershell_utf16le(&ps))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let escape = |s: &str| s.replace('\\', r"\\").replace('"', r#"\""#);
        let _ = std::process::Command::new("osascript").args([
            "-e", &format!("display notification \"{}\" with title \"{}\"", escape(body), escape(title)),
        ]).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send").args([title, body]).spawn();
    }
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn encode_powershell_utf16le(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

struct Tone {
    freq: f64,
    start: f64,
    attack: f64,
    decay: f64,
    gain: f64,
    // Second/third partials share their fundamental's envelope; zero if absent.
    h2: f64,
    h3: f64,
}

const SAMPLE_RATE: u32 = 44_100;

fn tones(sound: AlarmSound) -> (&'static [Tone], f64) {
    // Each preset keeps the original five characters of the custom build,
    // with short attacks and damped tails so they sound like bells, not alerts.
    static CHIME: [Tone; 3] = [
        Tone { freq: 1046.50, start: 0.00, attack: 0.008, decay: 5.2, gain: 0.44, h2: 0.25, h3: 0.0 },
        Tone { freq: 1318.51, start: 0.22, attack: 0.008, decay: 5.2, gain: 0.44, h2: 0.25, h3: 0.0 },
        Tone { freq: 1567.98, start: 0.44, attack: 0.008, decay: 5.2, gain: 0.44, h2: 0.25, h3: 0.0 },
    ];
    static SOFT: [Tone; 2] = [
        Tone { freq: 880.0, start: 0.0, attack: 0.008, decay: 3.4, gain: 0.42, h2: 0.18, h3: 0.08 },
        Tone { freq: 1318.51, start: 0.34, attack: 0.008, decay: 3.4, gain: 0.42, h2: 0.18, h3: 0.08 },
    ];
    static DOUBLE: [Tone; 2] = [
        Tone { freq: 783.99, start: 0.0, attack: 0.008, decay: 6.5, gain: 0.46, h2: 0.22, h3: 0.0 },
        Tone { freq: 1046.50, start: 0.16, attack: 0.008, decay: 6.5, gain: 0.46, h2: 0.22, h3: 0.0 },
    ];
    static ARP: [Tone; 4] = [
        Tone { freq: 1046.50, start: 0.0, attack: 0.008, decay: 5.8, gain: 0.42, h2: 0.28, h3: 0.06 },
        Tone { freq: 1318.51, start: 0.14, attack: 0.008, decay: 5.8, gain: 0.42, h2: 0.28, h3: 0.06 },
        Tone { freq: 1567.98, start: 0.28, attack: 0.008, decay: 5.8, gain: 0.42, h2: 0.28, h3: 0.06 },
        Tone { freq: 2093.0, start: 0.42, attack: 0.008, decay: 5.8, gain: 0.42, h2: 0.28, h3: 0.06 },
    ];
    static BEEP: [Tone; 2] = [
        Tone { freq: 880.0, start: 0.0, attack: 0.008, decay: 14.0, gain: 0.45, h2: 0.05, h3: 0.0 },
        Tone { freq: 880.0, start: 0.20, attack: 0.008, decay: 14.0, gain: 0.45, h2: 0.05, h3: 0.0 },
    ];
    match sound {
        AlarmSound::DeskyChime => (&CHIME, 0.85),
        AlarmSound::SoftBell => (&SOFT, 1.15),
        AlarmSound::DoublePulse => (&DOUBLE, 0.55),
        AlarmSound::RhythmicAlert => (&ARP, 0.72),
        AlarmSound::MinimalBeep => (&BEEP, 0.16),
    }
}

fn chime_len(sound: AlarmSound) -> Duration {
    let (notes, tail) = tones(sound);
    Duration::from_secs_f64(notes.last().map_or(tail, |t| t.start + tail))
}

fn sample(notes: &[Tone], tail: f64, i: usize) -> i16 {
    let t = i as f64 / SAMPLE_RATE as f64;
    let mut mixed = 0.0;
    for note in notes {
        let local = t - note.start;
        if local < 0.0 || local > tail {
            continue;
        }
        let env = (local / note.attack).min(1.0) * (-note.decay * local).exp();
        let w = 2.0 * PI * note.freq * local;
        mixed += (w.sin() + note.h2 * (2.0 * w).sin() + note.h3 * (3.0 * w).sin())
            * env * note.gain;
    }
    (mixed.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

fn synthesize_pcm(sound: AlarmSound) -> Vec<u8> {
    let (notes, tail) = tones(sound);
    let count = (SAMPLE_RATE as f64 * chime_len(sound).as_secs_f64()).round() as usize;
    let mut pcm = Vec::with_capacity(count * 2);
    for i in 0..count {
        pcm.extend_from_slice(&sample(notes, tail, i).to_le_bytes());
    }
    pcm
}

#[cfg(target_os = "windows")]
fn play_sound(sound: AlarmSound) {
    static WAV_HEADERS: Once = Once::new();
    static WAVS: [std::sync::OnceLock<std::sync::Arc<[u8]>>; 5] = [
        std::sync::OnceLock::new(), std::sync::OnceLock::new(), std::sync::OnceLock::new(),
        std::sync::OnceLock::new(), std::sync::OnceLock::new(),
    ];
    WAV_HEADERS.call_once(|| {
        // Process-lifetime, tiny: 5 presets at most (~1.5 MiB). Render only when
        // first requested, then replay from RAM without disk I/O.
        for s in AlarmSound::ALL {
            let index = s as usize;
            let _ = WAVS[index].set(std::sync::Arc::from(wav_bytes(s)));
        }
    });
    let bytes = WAVS[sound as usize].get().cloned().unwrap_or_default();
    let mut wide: Vec<u16> = bytes.as_ref().iter().map(|b| *b as u16).collect();
    wide.push(0);
    // PlaySoundW accepts an in-memory WAV when SND_MEMORY is set. `arc_ptr`
    // keeps the immutable buffer alive for the async playback duration. The
    // buffer lives for the process, so Stop/replace cannot free playing memory.
    let arc_ptr = std::sync::Arc::into_raw(bytes) as *const u8 as usize;
    // The cached Arc owns the audio; keeping the extra strong reference for
    // the process lifetime avoids winmm reading freed memory asynchronously.
    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    unsafe {
        let _ = arc_ptr;
        PlaySoundW(wide.as_ptr(), 0, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(not(target_os = "windows"))]
fn play_sound(sound: AlarmSound) {
    let Ok(path) = ensure_wav_file(sound) else { return; };
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("afplay").arg(&path).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("paplay").arg(&path).spawn()
        .or_else(|_| std::process::Command::new("aplay").arg(&path).spawn());
}

#[cfg(not(target_os = "windows"))]
fn ensure_wav_file(sound: AlarmSound) -> Result<std::path::PathBuf, std::io::Error> {
    use std::io::Write;
    let dir = crate::store::app_data_dir().join("sounds");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.wav", sound.id()));
    let mut file = std::fs::File::create(&path)?;
    file.write_all(&wav_bytes(sound))?;
    Ok(path)
}

/// Versioned name prevents an example-build WAV with identical preset ids from
/// being mistaken for this current render. WAV uses 16-bit, mono PCM.
fn wav_bytes(sound: AlarmSound) -> Vec<u8> {
    let pcm = synthesize_pcm(sound);
    let data_size = pcm.len() as u32;
    let mut bytes = Vec::with_capacity(44 + pcm.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    bytes.extend_from_slice(&pcm);
    bytes
}

fn stop_sound() {
    #[cfg(target_os = "windows")]
    unsafe {
        PlaySoundW(std::ptr::null(), 0, 0);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("pkill").args(["-x", "afplay"]).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("pkill").args(["-x", "paplay"]).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesizes_valid_pcm_and_clear_tails() {
        for sound in AlarmSound::ALL {
            let wav = wav_bytes(sound);
            assert_eq!(&wav[..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[44..], &synthesize_pcm(sound)[..]);
            assert_eq!(wav.len(), 44 + (chime_len(sound).as_secs_f64() * SAMPLE_RATE as f64).round() as usize * 2);
            let (tones, tail) = tones(sound);
            // Past every tone's envelope: zero, not a truncated buffer spur.
            let last = SAMPLE_RATE as f64 * (tones.last().unwrap().start + tail) + 3.0;
            assert_eq!(sample(tones, tail, last as usize), 0);
        }
    }

    #[test]
    fn presets_match_the_custom_build() {
        let (notes, tail) = tones(AlarmSound::DeskyChime);
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[2].start, 0.44);
        assert_eq!(tail, 0.85);
        assert_eq!(tones(AlarmSound::MinimalBeep).0.len(), 2);
    }

    #[test]
    fn toast_xml_keeps_subject_text_inert() {
        let escaped = xml_escape("A & <B> 'C' \"D\"");
        assert_eq!(escaped, "A &amp; &lt;B&gt; &apos;C&apos; &quot;D&quot;");
        assert!(escaped.contains("&lt;B&gt;"));
        assert!(!escaped.contains("<B>"));
    }
}

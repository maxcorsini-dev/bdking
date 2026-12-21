//! Azioni sul sistema: aprire file, masterizzare, avviso sonoro, spegnimento.

use std::path::Path;
use std::process::{Command, Stdio};

fn quiet(mut c: Command) -> std::io::Result<()> {
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.spawn().map(|_| ())
}

/// Apre un file di testo con l'editor del sistema.
pub fn open_text(path: &Path) -> std::io::Result<()> {
    let mut c = if cfg!(windows) {
        Command::new("notepad.exe")
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg("-t");
        c
    } else {
        Command::new("xdg-open")
    };
    c.arg(path);
    quiet(c)
}

/// Apre una cartella nel gestore file.
pub fn open_folder(path: &Path) -> std::io::Result<()> {
    let prog = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut c = Command::new(prog);
    c.arg(path);
    quiet(c)
}

/// Masterizza un'immagine ISO con lo strumento del sistema: su Windows apre
/// "Masterizzatore immagini disco", su macOS usa `hdiutil burn`.
pub fn burn_iso(iso: &Path) -> std::io::Result<()> {
    let mut c = if cfg!(windows) {
        Command::new("isoburn.exe")
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("hdiutil");
        c.arg("burn");
        c
    } else {
        Command::new("xdg-open")
    };
    c.arg(iso);
    quiet(c)
}

/// Avviso sonoro a fine lavoro.
pub fn beep() {
    let c = if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-Command",
            "[console]::beep(880,300); [console]::beep(1320,400)",
        ]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("afplay");
        c.arg("/System/Library/Sounds/Glass.aiff");
        c
    } else {
        let mut c = Command::new("canberra-gtk-play");
        c.args(["-i", "complete"]);
        c
    };
    let _ = quiet(c);
}

/// Spegne il computer. Su Windows con due minuti di attesa: `shutdown /a` lo annulla.
pub fn shutdown() -> std::io::Result<()> {
    let c = if cfg!(windows) {
        let mut c = Command::new("shutdown.exe");
        c.args([
            "/s",
            "/t",
            "120",
            "/c",
            "bdking ha finito: il computer si spegne tra 2 minuti.",
        ]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("osascript");
        c.args(["-e", "tell app \"System Events\" to shut down"]);
        c
    } else {
        let mut c = Command::new("systemctl");
        c.arg("poweroff");
        c
    };
    quiet(c)
}

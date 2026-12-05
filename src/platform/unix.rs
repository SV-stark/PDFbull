use std::sync::OnceLock;

/// Receiver end of the forwarded-command-line channel.
type ForwardedArgs = tokio::sync::mpsc::UnboundedReceiver<Vec<String>>;

/// Command lines forwarded by a second instance, for the UI to drain.
static FORWARD_RX: OnceLock<std::sync::Mutex<Option<ForwardedArgs>>> = OnceLock::new();

/// Takes the channel of command lines forwarded by a second instance.
pub fn take_forwarded_args() -> Option<ForwardedArgs> {
    FORWARD_RX.get()?.lock().ok()?.take()
}

/// Ensures only one primary PDFbull instance owns the local socket; secondary
/// launches forward their CLI arguments to the primary and return `Ok(true)`.
pub fn ensure_single_instance(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Stream, prelude::*};
    use std::io::Write;

    let name = "pdfbull-single-instance.sock".to_ns_name::<GenericNamespaced>()?;

    if let Ok(mut stream) = Stream::connect(name.clone()) {
        let json = serde_json::to_string(args)?;
        stream.write_all(json.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()?;
        return Ok(true);
    }

    // If a stale socket file remains from a crashed process on platforms using
    // filesystem-backed namespaced sockets, remove it before binding.
    let stale_path = std::env::temp_dir().join("pdfbull-single-instance.sock");
    if stale_path.exists() {
        let _ = std::fs::remove_file(&stale_path);
    }

    match ListenerOptions::new().name(name).create_sync() {
        Ok(listener) => {
            let (forward_tx, forward_rx) = tokio::sync::mpsc::unbounded_channel();
            let _ = FORWARD_RX.set(std::sync::Mutex::new(Some(forward_rx)));

            let spawned = std::thread::Builder::new()
                .name("pdfbull-single-instance".to_string())
                .spawn(move || {
                    use std::io::{BufRead, BufReader, Read};
                    for conn in listener.incoming() {
                        let Ok(stream) = conn else { continue };
                        let mut line = String::new();
                        if BufReader::new(stream.take(64 * 1024))
                            .read_line(&mut line)
                            .is_err()
                        {
                            continue;
                        }
                        match serde_json::from_str::<Vec<String>>(line.trim()) {
                            Ok(args) => {
                                if forward_tx.send(args).is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                tracing::warn!("Ignoring malformed single-instance payload: {e}");
                            }
                        }
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!("Could not start the single-instance listener thread: {e}");
            }
        }
        Err(e) => {
            tracing::warn!(
                "Could not bind the single-instance socket; file arguments from a \
                 second launch will not be forwarded: {e}"
            );
        }
    }

    Ok(false)
}

/// No-op on non-Windows platforms (Windows Jump Lists are OS-specific).
pub fn setup_jump_list(_paths: &[String]) {}

/// Best-effort dark mode detection on macOS and Linux desktops.
pub fn is_system_dark_mode() -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout).trim() == "Dark";
        }
        false
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(theme) = std::env::var("GTK_THEME")
            && theme.to_ascii_lowercase().contains("dark")
        {
            return true;
        }
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout).contains("prefer-dark");
        }
        false
    }
}

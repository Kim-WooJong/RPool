//! Driver detection is not a successful mount, nor a test of user data.
use crate::cli::Frontend;
use serde_json::{json, Value};

/// Report the same default choice used by the CLI. Never infer permissions
/// or a working filesystem from files on disk or a successful DLL load.
pub(crate) fn snapshot() -> Value {
    let built = Frontend::native_built();
    let native = Frontend::native_here();
    let auto = Frontend::Auto.resolve_with(true, native);
    let mut report = json!({
        "version": env!("CARGO_PKG_VERSION"), "os": std::env::consts::OS,
        "compiled_frontend": built, "detected_frontend": native,
        "auto_selection": auto, "mount_attempted": false,
        "auto_write_blocked": auto.blocks_mac_write(false),
        "note": "Detection only. This does not verify a mount, user permissions or pool access."
    });
    #[cfg(target_os = "macos")]
    {
        report["macfuse"] = crate::mount::macfuse_diagnostics();
        report["access"] = json!("macFUSE requires --native-read-only. Use an unmounted writable Explorer workspace for adding files. Explicit dav uses rclone NFS on macOS.");
    }
    #[cfg(windows)]
    {
        report["winfsp_dll_init"] = match built {
            Some(Frontend::Winfsp) => json!(native == Some(Frontend::Winfsp)),
            _ => Value::Null,
        };
        report["access"] = json!("WinFsp driver and mounted I/O are not tested by this command.");
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        report["access"] = json!("The build selection does not test kernel FUSE permissions.");
    }
    report
}

/// Standalone diagnostics, with a stable object rather than a bundle.
pub(crate) fn show(as_json: bool) -> anyhow::Result<()> {
    let report = snapshot();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if let Some(fields) = report.as_object() {
        for (key, value) in fields {
            if let Some(text) = value.as_str() {
                println!("{key}: {text}");
            } else {
                println!("{key}: {value}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn native_only_excludes_bundle_and_normal_checks() {
        let base = ["rpool", "doctor", "--native-only"];
        let parse = |args: &[&str]| {
            crate::cli::Cli::try_parse_from(base.into_iter().chain(args.iter().copied()))
        };
        assert!(parse(&["--json"]).is_ok());
        assert!(parse(&["--bundle", "bad.zip"]).is_err());
        assert!(parse(&["--local-only"]).is_err());
    }
}

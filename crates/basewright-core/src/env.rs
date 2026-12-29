//! Read the current environment name first, including when its value is empty.

pub fn get(name: &str) -> Option<String> {
    let process = |key: &str| std::env::var(key).ok();
    get_with(name, process).or_else(|| {
        let default = match name {
            "BASEWRIGHT_DATA_DIR" => "/data",
            "BASEWRIGHT_HOST" => "0.0.0.0",
            "BASEWRIGHT_IMAGE" => "ghcr.io/ossmalaysia/basewright",
            _ => return None,
        };
        // Apply image defaults to commands run through docker exec as well.
        (get_with("BASEWRIGHT_CONTAINER", process).as_deref() == Some("1")).then(|| default.to_string())
    })
}

/// Also accepts the old spelling when a saved configuration names a variable.
/// The lookup can use process environment variables or Cloudflare bindings.
pub fn get_with<T>(name: &str, lookup: impl Fn(&str) -> Option<T>) -> Option<T> {
    if let Some(suffix) = name.strip_prefix("BASEWRIGHT_") {
        lookup(name).or_else(|| lookup(&format!("KEELSON_{suffix}")))
    } else if let Some(suffix) = name.strip_prefix("KEELSON_") {
        lookup(&format!("BASEWRIGHT_{suffix}")).or_else(|| lookup(name))
    } else {
        lookup(name)
    }
}

/// Cloudflare accepts new locations without a Basewright update.
pub fn worker_location_hint(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|hint| !hint.is_empty())
}

/// Contracts and child processes cannot read the trusted site's settings.
pub fn reserved(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    upper.starts_with("BASEWRIGHT_LINK_") || upper.starts_with("KEELSON_LINK_")
}

/// Settings that hold Basewright's own secrets. A contract may name settings
/// (a webhook's address, a form's Turnstile secret), but never one of these.
pub fn private(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    let own = upper.strip_prefix("BASEWRIGHT_").or_else(|| upper.strip_prefix("KEELSON_"));
    reserved(name) || own.is_some_and(|rest| {
        ["SECRETS_KEY", "SETUP_CODE", "DATABASE_URL", "TUNNEL_TOKEN", "CLOUDFLARE_CLIENT_SECRET", "API_KEY", "AGENT_TOKEN"].contains(&rest)
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn child(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    for name in std::env::vars_os().map(|(k, _)| k) {
        if reserved(&name.to_string_lossy()) {
            cmd.env_remove(name);
        }
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::{get_with, worker_location_hint};

    #[test]
    fn location_hint_preserves_new_regions_and_skips_blank_or_missing_values() {
        assert_eq!(
            worker_location_hint(Some("  future-Region  ")),
            Some("future-Region")
        );
        assert_eq!(worker_location_hint(Some("  \t ")), None);
        assert_eq!(worker_location_hint(None), None);
    }

    #[test]
    fn reads_old_environment_name_when_new_name_is_absent() {
        let old = |key: &str| (key == "KEELSON_HOST").then_some("old.example");
        assert_eq!(get_with("BASEWRIGHT_HOST", old), Some("old.example"));
        let both = |key: &str| if key == "BASEWRIGHT_HOST" { Some("") } else { old(key) };
        assert_eq!(get_with("BASEWRIGHT_HOST", both), Some(""));
        assert_eq!(get_with("KEELSON_HOST", both), Some(""));
    }
}

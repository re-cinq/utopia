//! GitHub's webhook deliveries are trusted only when signed with an App's webhook secret.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::github_app::GithubApp;

const SIGNATURE_PREFIX: &str = "sha256=";

pub fn signature_matches(app: &GithubApp, body: &[u8], header: Option<&str>) -> bool {
    let Some(signature) = header
        .and_then(|value| value.strip_prefix(SIGNATURE_PREFIX))
        .and_then(decode_sha256_hex)
    else {
        return false;
    };
    let previous = app
        .webhook_secret_previous
        .as_deref()
        .filter(|secret| !secret.is_empty());
    [Some(app.webhook_secret.as_str()), previous]
        .into_iter()
        .flatten()
        .any(|secret| {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
                .expect("HMAC accepts keys of any length");
            mac.update(body);
            mac.verify_slice(&signature).is_ok()
        })
}

fn decode_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let mut decoded = [0u8; 32];
    for (byte, pair) in decoded.iter_mut().zip(hex.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(decoded)
}

/// Whether a delivery of this event is news to a source of this kind reading the repo on `webhook_host`.
pub fn wakes(
    event: &str,
    source_kind: &str,
    source_config: &serde_json::Value,
    webhook_host: &str,
) -> bool {
    let reads_pull_requests = source_config["include_pull_requests"].as_bool() == Some(true);
    let reads_event = match event {
        "push" => source_kind == "github_repo",
        "issues" | "issue_comment" => source_kind == "github_issues",
        "pull_request" => source_kind == "github_issues" && reads_pull_requests,
        _ => false,
    };
    let source_host = crate::github_issues::normalized_host(source_config["host"].as_str())
        .is_ok_and(|host| host == webhook_host);
    reads_event && source_host
}

#[cfg(test)]
#[path = "github_webhook_tests.rs"]
mod tests;

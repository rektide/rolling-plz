use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct CratesIoResponse {
    #[serde(rename = "crate")]
    krate: CrateInfo,
}

#[derive(Debug, Deserialize)]
struct CrateInfo {
    max_stable_version: Option<String>,
    max_version: String,
}

pub async fn check_update() -> anyhow::Result<()> {
    const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
    let latest_version = get_latest_version()
        .await
        .context("error while checking for updates")?;
    if latest_version == CURRENT_VERSION {
        println!("Your rolling-plz version ({CURRENT_VERSION}) is up to date");
    } else {
        println!(
            "Your rolling-plz version is {CURRENT_VERSION}. A newer version ({latest_version}) is available at https://crates.io/crates/rolling-plz"
        );
    }
    Ok(())
}

async fn get_latest_version() -> anyhow::Result<String> {
    let client = rolling_plz_core::http_client::http_client_builder()
        .build()
        .context("can't build HTTP client")?;
    let client_response = client
        .get("https://crates.io/api/v1/crates/rolling-plz")
        .send()
        .await
        .context("error while sending request")?
        .error_for_status()
        .context("crates.io returned an error status")?;

    let body = client_response
        .text()
        .await
        .context("can't read response body")?;

    extract_latest_version(&body)
}

fn extract_latest_version(body: &str) -> anyhow::Result<String> {
    let response: CratesIoResponse = serde_json::from_str(body).context("can't parse response")?;
    Ok(response
        .krate
        .max_stable_version
        .unwrap_or(response.krate.max_version))
}

#[cfg(test)]
mod tests {
    use super::extract_latest_version;

    #[test]
    fn stable_version_is_extracted() {
        let json = r#"{"crate":{"max_stable_version":"0.5.1","max_version":"0.6.0-alpha.1"}}"#;
        assert_eq!(extract_latest_version(json).unwrap(), "0.5.1");
    }

    #[test]
    fn max_version_fallback_is_extracted() {
        let json = r#"{"crate":{"max_stable_version":null,"max_version":"0.5.0-rc.1"}}"#;
        assert_eq!(extract_latest_version(json).unwrap(), "0.5.0-rc.1");
    }
}

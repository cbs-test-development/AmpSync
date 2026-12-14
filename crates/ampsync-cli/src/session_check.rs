//! Is a stored session still accepted by SharePoint? The probe itself lives in core
//! (`check_session`); this module decides *where* to probe and how to word the answer.
//!
//! The probe goes to the site that holds the pasted link (`ampsync_core::auth::probe_url`).

use ampsync_core::auth::Session;
use url::Url;

pub use ampsync_core::SessionStatus;
pub use ampsync_core::auth::probe_url::{host_root, site_url_for};

pub fn label(status: &SessionStatus) -> &'static str {
    match status {
        SessionStatus::Valid => "valid",
        SessionStatus::Expired => "expired",
        SessionStatus::Unknown => "unknown",
    }
}

/// Probe `session` against `site`.
pub async fn check(session: &Session, site: &Url) -> SessionStatus {
    ampsync_core::check_session(session, site).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(label(&SessionStatus::Valid), "valid");
        assert_eq!(label(&SessionStatus::Expired), "expired");
        assert_eq!(label(&SessionStatus::Unknown), "unknown");
    }
}

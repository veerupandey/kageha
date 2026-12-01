//! Shared browser identity and receipt values for hosted application confirmation.
use url::Url;

pub const ASHBY_CONFIRMATION_KIND: &str = "ashby_confirmation";
pub const ASHBY_CONFIRMATION_HEADING: &str = "Success";

#[derive(Debug, PartialEq, Eq)]
pub struct AshbyApplication {
    pub employer: String,
    pub job_id: String,
}

impl AshbyApplication {
    pub fn from_url(raw: &str) -> Option<Self> {
        let url = Url::parse(raw).ok()?;
        if url.scheme() != "https"
            || url.host_str() != Some("jobs.ashbyhq.com")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let path = url.path().strip_prefix('/')?;
        let mut parts = path.strip_suffix('/').unwrap_or(path).split('/');
        let (tenant, posting) = (parts.next()?, parts.next()?);
        if parts.next() != Some("application")
            || parts.next().is_some()
            || tenant.is_empty()
            || tenant.len() > 128
            || !tenant
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || !posting.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            || !posting.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return None;
        }
        let employer = format!("ashby:{tenant}");
        let job_id = format!("{employer}/{}", posting.to_ascii_lowercase());
        Some(Self { employer, job_id })
    }

    pub fn matches(raw: &str, job_id: &str, employer: &str) -> bool {
        Self::from_url(raw).is_some_and(|app| app.job_id == job_id && app.employer == employer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POSTING: &str = "7df0a996-5a9f-496f-9f8b-c302983765b2";

    #[test]
    fn ashby_identity_requires_the_hosted_application_and_its_exact_tenant_and_posting() {
        let address = format!("https://jobs.ashbyhq.com/decagon/{POSTING}/application");
        let identity = AshbyApplication::from_url(&address).unwrap();
        assert_eq!(identity.employer, "ashby:decagon");
        assert_eq!(identity.job_id, format!("ashby:decagon/{POSTING}"));
        assert!(AshbyApplication::matches(
            &format!("{address}/?source=referral"),
            &identity.job_id,
            &identity.employer,
        ));

        for other in [
            address.replace("/decagon/", "/other/"),
            address.replace(POSTING, "17f029a0-3d29-4028-bcc9-cdd554fe6710"),
            address.replace(POSTING, "invalid-posting"),
            address.replace("/application", "/"),
            address.replace("/application", "/application/extra"),
            address.replace("https:", "http:"),
            address.replace("ashbyhq.com", "ashbyhq.com.example.com"),
            address.replace("ashbyhq.com", "ashbyhq.com:8443"),
            address.replace("jobs.ashbyhq.com", "user@jobs.ashbyhq.com"),
        ] {
            assert!(
                !AshbyApplication::matches(&other, &identity.job_id, &identity.employer),
                "{other}"
            );
        }
    }
}

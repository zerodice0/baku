//! The only network transport available to the pinned asset store.
use crate::{AssetSpec, ExtError, ExtErrorCode, ExtResult};
use std::time::{Duration, Instant};
use ureq::unversioned::{
    resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};

#[derive(Debug)]
struct PublicResolver;
impl Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        if !addresses
            .iter()
            .all(|a| crate::assets::public_address(a.ip()))
        {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(addresses)
    }
}

const MAX_REDIRECTS: usize = 5;

fn invalid_redirect() -> ExtError {
    ExtError::new(ExtErrorCode::IoError, "invalid asset redirect")
}

fn follow<T>(
    start: &str,
    mut get: impl FnMut(&str) -> ExtResult<http::Response<T>>,
) -> ExtResult<T> {
    let mut url = start.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        AssetSpec::validate_source(Some(&url))?;
        let response = get(&url)?;
        match response.status().as_u16() {
            200 => return Ok(response.into_body()),
            301 | 302 | 303 | 307 | 308 if hop < MAX_REDIRECTS => {}
            _ => break,
        }
        let mut locations = response.headers().get_all(http::header::LOCATION).iter();
        let location = locations
            .next()
            .and_then(|v| v.to_str().ok())
            .ok_or_else(invalid_redirect)?;
        if locations.next().is_some()
            || location.is_empty()
            || !location.bytes().all(|b| b.is_ascii_graphic())
            || location.contains(['\\', '#'])
        {
            return Err(invalid_redirect());
        }
        // Preserve raw authorities for validation: URL normalization can erase
        // empty userinfo or reinterpret numeric hosts. Join only relative paths.
        url = if location.starts_with("//") {
            format!("https:{location}")
        } else if location.split(['/', '?']).next().unwrap().contains(':') {
            location.to_owned()
        } else {
            url::Url::parse(&url)
                .and_then(|base| base.join(location))
                .map_err(|_| invalid_redirect())?
                .into()
        };
    }
    Err(ExtError::new(
        ExtErrorCode::IoError,
        "expected HTTPS 200 within five redirects",
    ))
}

pub fn download(url: &str) -> ExtResult<Box<dyn std::io::Read>> {
    download_from_origin(url, None)
}

pub fn download_authenticated(url: &str, library_url: &str, token: &str) -> ExtResult<Box<dyn std::io::Read>> {
    AssetSpec::validate_source(Some(library_url))?;
    let origin = url::Url::parse(library_url).map_err(|_| invalid_redirect())?.origin();
    let mut header = http::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| ExtError::new(ExtErrorCode::IoError, "invalid asset authentication token"))?;
    header.set_sensitive(true);
    download_from_origin(url, Some((origin, header)))
}

fn download_from_origin(url: &str, auth: Option<(url::Origin, http::HeaderValue)>) -> ExtResult<Box<dyn std::io::Read>> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let body = follow(url, |url| {
        // Fresh GET per hop: no inherited headers, cookies, proxy or implicit
        // redirects. PublicResolver checks the exact addresses used for TLS.
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(deadline.saturating_duration_since(Instant::now())))
            .build();
        let mut request = ureq::Agent::with_parts(config, DefaultConnector::default(), PublicResolver).get(url);
        if let Some((origin, token)) = &auth
            && url::Url::parse(url).is_ok_and(|parsed| parsed.origin() == *origin)
        {
            request = request.header(http::header::AUTHORIZATION, token.clone());
        }
        request.call().map_err(|e| {
            let detail = if auth.is_some() { "authenticated asset download failed".to_owned() } else { format!("asset download: {e}") };
            ExtError::new(ExtErrorCode::IoError, detail)
        })
    })?;
    Ok(Box::new(body.into_reader()))
}

/// Run the real redirect and staging paths with scripted HTTP responses.
#[cfg(any(test, feature = "test-hooks"))]
pub fn resolve_scripted(
    project: &std::path::Path,
    cache: &std::path::Path,
    spec: &AssetSpec,
    mut get: impl FnMut(&str) -> http::Response<Vec<u8>>,
) -> ExtResult<(std::path::PathBuf, usize)> {
    use crate::assets::{READ_BYTES, resolve};
    READ_BYTES.set(0);
    let (view, _) = resolve(project, "test", spec, Some(cache), |url| {
        let bytes = follow(url, |url| Ok(get(url)))?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    })?;
    Ok((view, READ_BYTES.get()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::Response;

    #[test]
    fn refuses_unsafe_redirects_before_the_next_get() {
        for target in [
            "http://cdn.example.org/file",
            "https://192.168.0.1/file",
            "//[::ffff:127.0.0.1]/file",
            "https://@cdn.example.org/file",
        ] {
            let result = follow("https://example.org/start", |url| {
                assert_eq!(url, "https://example.org/start");
                Ok(Response::builder()
                    .status(302)
                    .header("location", target)
                    .body(())
                    .unwrap())
            });
            assert!(result.is_err(), "{target}");
        }
    }

    #[test]
    fn redirect_loop_stops_after_five_hops() {
        let mut gets = 0;
        let result = follow("https://example.org/loop", |_| {
            gets += 1;
            Ok(Response::builder()
                .status(307)
                .header("location", "/loop")
                .body(())
                .unwrap())
        });
        assert!(result.is_err());
        assert_eq!(gets, 6);
    }
}

//! Comparing page addresses: whether a link led to another page or another site, whether a
//! link looks made to lead on, and the address that identifies a page.
//!
//! Collected links often point at a page that only leads on to the page with the video.
//! Nothing here knows a particular site.

use sha2::{Digest, Sha256};
use url::Url;

/// Path segments of links whose only purpose is to lead somewhere else.
const LEADING_SEGMENTS: &[&str] = &[
    "out", "go", "goto", "redirect", "redir", "jump", "leave", "away", "exit", "external", "click",
];
/// Parameters that name where a visitor came from, not where the link leads.
const ORIGIN_PARAMETERS: &[&str] = &["ref", "referer", "referrer", "from", "origin"];
/// Endings of media files. Their query is only a signature or an expiry time, not part of
/// what they are.
const MEDIA_FILES: &[&str] = &[
    ".mp4", ".m4v", ".webm", ".mov", ".mkv", ".flv", ".m3u8", ".mpd", ".mp3", ".m4a", ".ogg",
];

/// Whether both addresses belong to one site: the same host, or one a subdomain of the
/// other. `www.` makes no difference.
pub fn same_site(left: &str, right: &str) -> bool {
    let (Some(left), Some(right)) = (host(left), host(right)) else {
        return false;
    };
    left == right || left.ends_with(&format!(".{right}")) || right.ends_with(&format!(".{left}"))
}

/// Whether both addresses are the same page: the same host (with or without `www.`) and
/// path. The scheme, the query and the fragment are left out, because pages rewrite those
/// in place.
pub fn same_page(left: &str, right: &str) -> bool {
    let page = |value: &str| {
        let url = Url::parse(value).ok()?;
        Some((
            host(value)?,
            url.port(),
            url.path().trim_end_matches('/').to_owned(),
        ))
    };
    matches!((page(left), page(right)), (Some(left), Some(right)) if left == right)
}

/// Whether a link looks made to lead on to another page: a site's front page with
/// parameters (`https://example.com/?l=…`), a path such as `/out/…`, or another site's
/// address among the parameters. Only a reason to look where it leads, never proof.
pub fn leads_on(link: &str) -> bool {
    let Ok(url) = Url::parse(link) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    if url.path() == "/" && url.query().is_some_and(|query| !query.is_empty()) {
        return true;
    }
    if url.path_segments().is_some_and(|mut segments| {
        segments.any(|segment| {
            LEADING_SEGMENTS
                .iter()
                .any(|leading| segment.eq_ignore_ascii_case(leading))
        })
    }) {
        return true;
    }
    url.query_pairs().any(|(name, value)| {
        let name = name.to_ascii_lowercase();
        !ORIGIN_PARAMETERS.contains(&name.as_str())
            && !name.starts_with("utm_")
            && (value.starts_with("http://") || value.starts_with("https://"))
            && !same_site(link, &value)
    })
}

/// Whether a file name or path ends like a video, an audio file or a stream's playlist.
pub fn is_media_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    MEDIA_FILES.iter().any(|ending| name.ends_with(ending))
}

/// The address that identifies a page: without the scheme, `www.`, a trailing slash and
/// the fragment, and for a media file without the query, which only signs it.
pub fn page_address(value: &str) -> String {
    let (Ok(url), Some(host)) = (Url::parse(value), host(value)) else {
        return value.to_owned();
    };
    let port = url
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    let path = url.path().trim_end_matches('/');
    match url
        .query()
        .filter(|query| !query.is_empty() && !is_media_file(path))
    {
        Some(query) => format!("{host}{port}{path}?{query}"),
        None => format!("{host}{port}{path}"),
    }
}

/// Eight hex digits that stand for a page's [`page_address`]. Stored in file names and
/// records, so the result for an address must never change.
pub fn page_mark(value: &str) -> String {
    Sha256::digest(page_address(value).as_bytes())[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn host(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subdomain_is_the_same_site_and_a_look_alike_is_not() {
        for (left, right, same) in [
            ("https://www.a.example/x", "http://a.example/y", true),
            ("https://video.a.example/", "https://a.example/", true),
            ("https://nota.example/", "https://a.example/", false),
            ("https://a.example/", "https://b.example/", false),
            ("not an address", "https://a.example/", false),
        ] {
            assert_eq!(same_site(left, right), same, "{left} {right}");
        }
    }

    #[test]
    fn a_page_stays_the_same_when_only_its_query_or_scheme_changes() {
        for (left, right, same) in [
            (
                "http://a.example/watch/1",
                "https://www.a.example/watch/1/?t=9#c",
                true,
            ),
            (
                "https://a.example/watch/1",
                "https://a.example/watch/2",
                false,
            ),
            ("https://a.example/?l=1", "https://b.example/?l=1", false),
            ("http://a.example:81/x", "http://a.example:82/x", false),
        ] {
            assert_eq!(same_page(left, right), same, "{left} {right}");
        }
    }

    #[test]
    fn links_made_to_lead_on_are_told_from_pages() {
        for (link, leads) in [
            ("https://www.hogehoge.example/?l=abc/hogehoge&", true),
            ("https://a.example/out/123", true),
            (
                "https://a.example/x?url=https%3A%2F%2Fb.example%2Fwatch%2F1",
                true,
            ),
            ("https://a.example/", false),
            ("https://a.example/watch/1", false),
            ("https://a.example/watch?v=1", false),
            (
                "https://a.example/watch/1?ref=https%3A%2F%2Fb.example%2F",
                false,
            ),
            (
                "https://a.example/x?image=https%3A%2F%2Fcdn.a.example%2F1.jpg",
                false,
            ),
            ("https://a.example/outside/1", false),
            ("file:///C:/?l=1", false),
        ] {
            assert_eq!(leads_on(link), leads, "{link}");
        }
    }

    #[test]
    fn a_pages_query_identifies_it_and_a_files_query_does_not() {
        assert_eq!(
            page_address("https://www.a.example/?l=1/x&#top"),
            "a.example?l=1/x&"
        );
        assert_eq!(
            page_address("https://cdn.example/v/index.m3u8?token=1"),
            page_address("http://cdn.example/v/index.m3u8?token=2")
        );
        assert_ne!(
            page_mark("https://a.example/?l=1/x&"),
            page_mark("https://a.example/?l=2/x&")
        );
    }

    #[test]
    fn the_mark_of_an_address_never_changes() {
        // Written into file names and records; a new value would download everything again.
        assert_eq!(
            page_mark("https://www.a.example/watch/1/"),
            page_mark("http://a.example/watch/1")
        );
        assert_eq!(page_mark("https://a.example/watch/1"), "2c6d9850");
    }
}

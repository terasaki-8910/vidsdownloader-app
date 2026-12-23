//! Reading a pasted share link.

use url::Url;

use super::ShareRef;

const DOMAINS: [&str; 2] = ["mypikpak.com", "mypikpak.net"];

/// Shorter parts of a URL are words like `all`, not file or folder ids.
const MIN_HINT_CHARS: usize = 8;

/// `None` when `url` is not a PikPak share link.
pub fn parse_share_url(url: &str) -> Option<ShareRef> {
    let url = Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    let is_pikpak = DOMAINS.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    });
    if !is_pikpak {
        return None;
    }
    let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
    if segments.next()? != "s" {
        return None;
    }
    let share_id = segments.next().filter(|id| id.chars().all(is_id_char))?;

    let mut hints: Vec<String> = Vec::new();
    let mut add = |part: &str| {
        if part.len() >= MIN_HINT_CHARS
            && part.chars().all(is_id_char)
            && part != share_id
            && !hints.iter().any(|hint| hint == part)
        {
            hints.push(part.to_owned());
        }
    };
    segments.for_each(&mut add);
    for (_, value) in url.query_pairs() {
        add(&value);
    }
    if let Some(fragment) = url.fragment() {
        fragment.split(|c| !is_id_char(c)).for_each(&mut add);
    }
    Some(ShareRef {
        share_id: share_id.to_owned(),
        hints,
    })
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_domains_and_their_subdomains_are_shares() {
        for url in [
            "https://mypikpak.com/s/VOabc123",
            "http://mypikpak.net/s/VOabc123",
            "https://www.mypikpak.com/s/VOabc123/",
            "  https://DRIVE.MyPikPak.com/s/VOabc123  ",
        ] {
            let share = parse_share_url(url).unwrap_or_else(|| panic!("{url}"));
            assert_eq!(share.share_id, "VOabc123", "{url}");
            assert!(share.hints.is_empty(), "{url}");
        }
    }

    #[test]
    fn other_hosts_paths_and_schemes_are_not() {
        for url in [
            "https://evilmypikpak.com/s/VOabc123",
            "https://mypikpak.com.example.org/s/VOabc123",
            "https://example.com/?u=https://mypikpak.com/s/VOabc123",
            "https://mypikpak.com@example.com/s/VOabc123",
            "https://mypikpak.com/drive/VOabc123",
            "https://mypikpak.com/s/",
            "https://mypikpak.com/s/a%20b",
            "ftp://mypikpak.com/s/VOabc123",
            "mypikpak.com/s/VOabc123",
            "not a url",
        ] {
            assert_eq!(parse_share_url(url), None, "{url}");
        }
    }

    #[test]
    fn hints_come_from_the_path_the_query_and_the_fragment() {
        let share = parse_share_url(
            "https://mypikpak.com/s/VOshare001/VOfolder01/short/VOfile0001\
             ?act=play&file=VOquery_01&again=VOfolder01#/list/VOfrag-001?tab=all",
        )
        .unwrap();
        assert_eq!(share.share_id, "VOshare001");
        assert_eq!(
            share.hints,
            ["VOfolder01", "VOfile0001", "VOquery_01", "VOfrag-001"]
        );
    }
}

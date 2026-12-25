//! Reading a pasted share link, and writing one that shows a folder.
//!
//! PikPak's web page does not put a folder's or file's id into its URLs as it is. In
//! `/s/<share id>/<folder>/<folder in it>` every part after the share id is the id mixed with
//! the share id: both without their last two characters, read as base64url, are XORed and
//! written as base64url again; the id's own last two characters follow, then `_` and the id's
//! first three characters. An id written plainly works in a URL too.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use url::Url;

use super::ShareRef;

const DOMAINS: [&str; 2] = ["mypikpak.com", "mypikpak.net"];

/// Shorter parts of a URL are words like `all`, not file or folder ids.
const MIN_HINT_CHARS: usize = 8;

/// The characters of an id a URL shows as they are, at the id's end.
const PLAIN_END: usize = 2;
/// The id's first characters, repeated in the URL behind a `_`.
const CHECK: usize = 3;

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

    let segments: Vec<&str> = segments.collect();
    let ids: Vec<Option<String>> = segments
        .iter()
        .map(|segment| id_of(segment, share_id))
        .collect();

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
    for (segment, id) in segments.iter().zip(&ids) {
        add(id.as_deref().unwrap_or(segment));
    }
    for (_, value) in url.query_pairs() {
        add(&value);
    }
    if let Some(fragment) = url.fragment() {
        fragment.split(|c| !is_id_char(c)).for_each(&mut add);
    }
    Some(ShareRef {
        share_id: share_id.to_owned(),
        from_root: !matches!(segments[..], [only] if only.len() == share_id.len()),
        // With a part that names nothing the way down is not known.
        path: ids.into_iter().collect::<Option<_>>().unwrap_or_default(),
        hints,
    })
}

/// The share's page that shows the last of `folder_ids`, which lead there from the share's
/// root, as PikPak's own page writes it.
pub fn share_page_url(share_id: &str, folder_ids: &[String]) -> String {
    let mut url = format!("https://mypikpak.com/s/{share_id}");
    for id in folder_ids {
        url.push('/');
        match mixed(id, share_id) {
            Some(mixed) => {
                url.push_str(&mixed);
                url.push('_');
                url.push_str(&id[..CHECK]);
            }
            None => url.push_str(id),
        }
    }
    url
}

/// The file or folder id a part of a share URL's path stands for.
fn id_of(segment: &str, share_id: &str) -> Option<String> {
    if !segment.chars().all(is_id_char) {
        return None;
    }
    // Ids have the share id's length.
    if segment.len() == share_id.len() {
        return Some(segment.to_owned());
    }
    let (rest, check) = segment.split_at_checked(share_id.len())?;
    let start = check.strip_prefix('_').filter(|s| s.len() == CHECK)?;
    mixed(rest, share_id).filter(|id| id.starts_with(start))
}

/// `id` mixed with the share id, which is also the way back; `None` when they do not fit.
fn mixed(id: &str, share_id: &str) -> Option<String> {
    let ascii = id.is_ascii() && share_id.is_ascii();
    if !ascii || id.len() != share_id.len() || id.len() < PLAIN_END + CHECK {
        return None;
    }
    let (id, end) = id.split_at(id.len() - PLAIN_END);
    let mut bytes = URL_SAFE_NO_PAD.decode(id).ok()?;
    let key = URL_SAFE_NO_PAD.decode(&share_id[..id.len()]).ok()?;
    for (byte, key) in bytes.iter_mut().zip(key) {
        *byte ^= key;
    }
    Some(URL_SAFE_NO_PAD.encode(bytes) + end)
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

    // From the tests of pikpaktui, which reads the same URLs; JDownloader's plugin for PikPak
    // describes the same rule.
    const SHARE: &str = "VOIQ0QFrIMiPE8EFPZYJKKxpo1";
    const FOLDER: &str = "VOIOttsOuejt-xC4FGHohrzpo1";
    const FOLDER_IN_URL: &str = "AAAeZ9plmSBi6NG9KffhrhCAo1_VOI";

    #[test]
    fn the_folders_in_a_url_are_turned_into_ids() {
        let deep = share_page_url(SHARE, &[FOLDER.to_owned(), SHARE.to_owned()]);
        assert_eq!(
            deep,
            format!(
                "https://mypikpak.com/s/{SHARE}/{FOLDER_IN_URL}/AAAAAAAAAAAAAAAAAAAAAAAAo1_VOI"
            )
        );
        let share = parse_share_url(&format!("{deep}?act=play")).unwrap();
        assert_eq!(share.path, [FOLDER, SHARE]);
        assert!(share.from_root);
        assert_eq!(share.hints, [FOLDER]);

        // Written plainly it is the id itself.
        let plain = parse_share_url(&format!("https://mypikpak.com/s/{SHARE}/{FOLDER}")).unwrap();
        assert_eq!(plain.path, [FOLDER]);
        assert!(!plain.from_root);
        let one = parse_share_url(&format!("https://mypikpak.com/s/{SHARE}/{FOLDER_IN_URL}"));
        assert!(one.unwrap().from_root);
        assert_eq!(plain.hints, [FOLDER]);
    }

    #[test]
    fn a_path_that_names_no_folder_leads_nowhere() {
        for path in [
            "AAAeZ9plmSBi6NG9KffhrhCAo1_BAD",
            "AAAeZ9plmSBi6NG9KffhrhCAo1-VOI",
            "AAAeZ9plmSBi6NG9KffhrhCAo1_VO",
            "AAAeZ9plmSBi6NG9KffhrhCAo1_VOIx",
            "all",
            "AAAeZ9plmSBi6NG9KffhrhCAo1_VOI/all",
            "%E6%97%85",
        ] {
            let url = format!("https://mypikpak.com/s/{SHARE}/{path}");
            let share = parse_share_url(&url).unwrap_or_else(|| panic!("{path}"));
            assert!(share.path.is_empty(), "{path}");
        }
        assert!(
            parse_share_url("https://mypikpak.com/s/abc/abc_abc")
                .unwrap()
                .path
                .is_empty()
        );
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
